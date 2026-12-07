//! An in-process Telnet server and SOCKS5 proxy for tests.
//!
//! [`TestServer`] listens on a loopback port and behaves like a small login host:
//! it negotiates the options a terminal server asks for (TERMINAL-TYPE, NAWS, ECHO,
//! SUPPRESS-GO-AHEAD and BINARY), asks for a login and a password, and then runs a
//! line shell with a few commands. Everything it learns - the reported terminal
//! type, each window size, the decoded bytes the client sent, whether BINARY is in
//! effect each way - can be read back. [`BinaryMode`] picks whether it offers BINARY
//! itself, only agrees when asked, or refuses it.
//!
//! [`TestSocksProxy`] is a SOCKS5 proxy with optional user/password sign-in that
//! records the targets it was asked for, unresolved, so a test can tell that the
//! name reached the proxy (remote DNS).
//!
//! Shell commands, each ended by Enter:
//!
//! * `size` prints the last window size as `COLSxROWS`;
//! * `term` prints the reported terminal type;
//! * `bytes` prints `<`, 255, 0, 255, `>` - binary data with Telnet escaping;
//! * `crlf` prints [`CRLF_PAYLOAD`] as it is, without NVT padding, so it arrives
//!   intact only where the server sends in BINARY;
//! * `exit` prints `logout` and closes the connection;
//! * anything else is printed back as `you typed: …`.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use shellune_ssh::proxy::Cancel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::command::{DO, DONT, IAC, SB, SE, WILL, WONT};
use crate::option::{BINARY, ECHO, NAWS, SUPPRESS_GO_AHEAD, TERMINAL_TYPE};
use crate::protocol::escape_iac;

/// The user the test server accepts.
pub const USER: &str = "shellune";

/// The password the test server accepts.
pub const PASSWORD: &str = "t3lnet-pa55word";

/// The banner printed after a successful login.
pub const WELCOME: &str = "Welcome to the Shellune Telnet test server";

/// The shell prompt.
pub const PROMPT: &str = "$ ";

/// What the `crlf` command prints: carriage returns bare, before a NUL and before a
/// line feed - the bytes the NVT rules rewrite when BINARY is not in effect.
pub const CRLF_PAYLOAD: &[u8] = b"<\r\0\r\n\r>";

/// How the test server treats BINARY (RFC 856).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BinaryMode {
    /// Offers `WILL BINARY` and `DO BINARY` itself when the connection opens.
    #[default]
    Offer,
    /// Does not offer BINARY but agrees to it in either direction when asked.
    Accept,
    /// Does not offer BINARY and answers a request with `WONT`/`DONT`.
    Refuse,
}

/// What the test server has seen so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// Connections accepted.
    pub connections: usize,
    /// Successful logins.
    pub logins: usize,
    /// The terminal type the client reported, the latest one.
    pub terminal_type: Option<String>,
    /// Every window size the client reported, in order, as columns and rows.
    pub window_sizes: Vec<(u16, u16)>,
    /// The client's data bytes with the Telnet protocol taken out.
    pub received: Vec<u8>,
    /// Options the client sent `WILL` for.
    pub client_will: Vec<u8>,
    /// Options the client sent `DO` for.
    pub client_do: Vec<u8>,
    /// Options the client sent `WONT` or `DONT` for.
    pub client_refused: Vec<u8>,
    /// The server sends in BINARY: the client agreed with `DO BINARY`.
    pub server_binary: bool,
    /// The client sends in BINARY: it sent `WILL BINARY` and the server agreed.
    pub client_binary: bool,
}

impl Observed {
    /// The last window size reported.
    #[must_use]
    pub fn window_size(&self) -> Option<(u16, u16)> {
        self.window_sizes.last().copied()
    }
}

/// A listener on its own thread and runtime, stopped when dropped.
struct Background {
    port: u16,
    stop: Cancel,
    thread: Option<JoinHandle<()>>,
}

impl Background {
    fn start<F, Fut>(name: &str, serve: F) -> io::Result<Self>
    where
        F: Fn(TcpStream) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let listener = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let stop = Cancel::new();
        let accept_stop = stop.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                runtime.block_on(async move {
                    let Ok(listener) = TcpListener::from_std(listener) else {
                        return;
                    };
                    loop {
                        tokio::select! {
                            biased;
                            () = accept_stop.cancelled() => break,
                            accepted = listener.accept() => {
                                if let Ok((socket, _)) = accepted {
                                    let _ = socket.set_nodelay(true);
                                    tokio::spawn(serve(socket));
                                }
                            }
                        }
                    }
                });
                // Dropping the runtime here ends every open connection.
            })?;
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        self.stop.fire();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An in-process Telnet server on a loopback port.
pub struct TestServer {
    background: Background,
    observed: Arc<Mutex<Observed>>,
}

impl std::fmt::Debug for TestServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestServer")
            .field("port", &self.background.port)
            .finish_non_exhaustive()
    }
}

impl TestServer {
    /// A server that asks for [`USER`] and [`PASSWORD`] before its shell.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the loopback port or starting the thread.
    pub fn start() -> io::Result<Self> {
        Self::start_with(true, BinaryMode::Offer)
    }

    /// A server that opens its shell at once.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the loopback port or starting the thread.
    pub fn start_without_login() -> io::Result<Self> {
        Self::start_with(false, BinaryMode::Offer)
    }

    /// A server that asks for a login first when `login` is set and treats BINARY
    /// the way `binary` says.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the loopback port or starting the thread.
    pub fn start_with(login: bool, binary: BinaryMode) -> io::Result<Self> {
        let observed = Arc::new(Mutex::new(Observed::default()));
        let shared = Arc::clone(&observed);
        let background = Background::start("shellune-telnet-testserver", move |socket| {
            serve(socket, login, binary, Arc::clone(&shared))
        })?;
        Ok(Self {
            background,
            observed,
        })
    }

    /// The loopback address the server listens on.
    #[must_use]
    pub fn host(&self) -> &'static str {
        "127.0.0.1"
    }

    /// The port the server listens on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.background.port
    }

    /// A copy of what the server has seen so far.
    #[must_use]
    pub fn observed(&self) -> Observed {
        self.observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Waits up to `timeout` for `condition` to hold; returns whether it did.
    pub fn wait_until(&self, timeout: Duration, condition: impl Fn(&Observed) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if condition(&self.observed()) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops listening and closes every open connection.
    pub fn stop(&mut self) {
        self.background.stop();
    }
}

/// Where a connection is in its login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Login,
    Password,
    Shell,
}

/// Where the server is inside the command syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parse {
    Data,
    Iac,
    Option(u8),
    Sub,
    SubIac,
}

struct Connection {
    observed: Arc<Mutex<Observed>>,
    stage: Stage,
    parse: Parse,
    sub: Vec<u8>,
    line: Vec<u8>,
    user: Vec<u8>,
    /// The previous data byte ended a line with CR, so an LF or NUL after it is
    /// part of the same line end.
    after_cr: bool,
    asked_terminal_type: bool,
    closing: bool,
    binary: BinaryMode,
    /// This connection sends in BINARY.
    server_binary: bool,
    /// The client sends in BINARY on this connection.
    client_binary: bool,
}

async fn serve(
    mut socket: TcpStream,
    login: bool,
    binary: BinaryMode,
    observed: Arc<Mutex<Observed>>,
) {
    lock(&observed).connections += 1;
    let mut connection = Connection {
        observed,
        stage: if login { Stage::Login } else { Stage::Shell },
        parse: Parse::Data,
        sub: Vec::new(),
        line: Vec::new(),
        user: Vec::new(),
        after_cr: false,
        asked_terminal_type: false,
        closing: false,
        binary,
        server_binary: false,
        client_binary: false,
    };
    let mut out = vec![
        IAC,
        DO,
        TERMINAL_TYPE,
        IAC,
        DO,
        NAWS,
        IAC,
        WILL,
        ECHO,
        IAC,
        WILL,
        SUPPRESS_GO_AHEAD,
        IAC,
        DO,
        SUPPRESS_GO_AHEAD,
    ];
    if binary == BinaryMode::Offer {
        out.extend_from_slice(&[IAC, WILL, BINARY, IAC, DO, BINARY]);
    }
    out.extend_from_slice(if login { b"login: " } else { PROMPT.as_bytes() });
    let mut buffer = vec![0; 4096];
    loop {
        if !out.is_empty() && socket.write_all(&out).await.is_err() {
            return;
        }
        out.clear();
        if connection.closing {
            let _ = socket.shutdown().await;
            return;
        }
        let read = match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        for &byte in &buffer[..read] {
            connection.receive(byte, &mut out);
            if connection.closing {
                break;
            }
        }
    }
}

impl Connection {
    fn receive(&mut self, byte: u8, out: &mut Vec<u8>) {
        match self.parse {
            Parse::Data => {
                if byte == IAC {
                    self.parse = Parse::Iac;
                } else {
                    self.data(byte, out);
                }
            }
            Parse::Iac => {
                self.parse = match byte {
                    IAC => {
                        self.data(IAC, out);
                        Parse::Data
                    }
                    WILL | WONT | DO | DONT => Parse::Option(byte),
                    SB => {
                        self.sub.clear();
                        Parse::Sub
                    }
                    _ => Parse::Data,
                };
            }
            Parse::Option(verb) => {
                self.parse = Parse::Data;
                self.option(verb, byte, out);
            }
            Parse::Sub => {
                if byte == IAC {
                    self.parse = Parse::SubIac;
                } else {
                    self.sub.push(byte);
                }
            }
            Parse::SubIac => {
                if byte == IAC {
                    self.sub.push(IAC);
                    self.parse = Parse::Sub;
                } else {
                    self.parse = Parse::Data;
                    self.subnegotiation();
                }
            }
        }
    }

    fn option(&mut self, verb: u8, option: u8, out: &mut Vec<u8>) {
        {
            let mut observed = lock(&self.observed);
            match verb {
                WILL => {
                    observed.client_will.push(option);
                    if option == TERMINAL_TYPE && !self.asked_terminal_type {
                        self.asked_terminal_type = true;
                        out.extend_from_slice(&[IAC, SB, TERMINAL_TYPE, 1, IAC, SE]);
                    }
                }
                DO => observed.client_do.push(option),
                _ => observed.client_refused.push(option),
            }
        }
        if option == BINARY {
            self.binary_option(verb, out);
        }
    }

    /// The server's side of BINARY. An offer it made is answered by the client's
    /// `WILL`/`DO`, which it does not acknowledge again; a request it did not offer
    /// is agreed to or refused once, depending on the mode.
    fn binary_option(&mut self, verb: u8, out: &mut Vec<u8>) {
        let refuse = self.binary == BinaryMode::Refuse;
        let acknowledge = self.binary == BinaryMode::Accept;
        match verb {
            WILL if refuse => out.extend_from_slice(&[IAC, DONT, BINARY]),
            WILL if !self.client_binary => {
                self.client_binary = true;
                if acknowledge {
                    out.extend_from_slice(&[IAC, DO, BINARY]);
                }
            }
            DO if refuse => out.extend_from_slice(&[IAC, WONT, BINARY]),
            DO if !self.server_binary => {
                self.server_binary = true;
                if acknowledge {
                    out.extend_from_slice(&[IAC, WILL, BINARY]);
                }
            }
            WONT => self.client_binary = false,
            DONT => self.server_binary = false,
            _ => {}
        }
        let mut observed = lock(&self.observed);
        observed.server_binary = self.server_binary;
        observed.client_binary = self.client_binary;
    }

    fn subnegotiation(&mut self) {
        let sub = std::mem::take(&mut self.sub);
        let mut observed = lock(&self.observed);
        match sub.as_slice() {
            [NAWS, w1, w0, h1, h0] => {
                let cols = u16::from_be_bytes([*w1, *w0]);
                let rows = u16::from_be_bytes([*h1, *h0]);
                observed.window_sizes.push((cols, rows));
            }
            [TERMINAL_TYPE, 0, name @ ..] => {
                observed.terminal_type = Some(String::from_utf8_lossy(name).into_owned());
            }
            _ => {}
        }
    }

    fn data(&mut self, byte: u8, out: &mut Vec<u8>) {
        lock(&self.observed).received.push(byte);
        let after_cr = std::mem::take(&mut self.after_cr);
        match byte {
            b'\n' if after_cr => {}
            // Without BINARY a NUL after CR is the padding of a bare carriage return.
            0 if after_cr && !self.client_binary => {}
            b'\r' | b'\n' => {
                self.after_cr = byte == b'\r';
                out.extend_from_slice(b"\r\n");
                let line = std::mem::take(&mut self.line);
                self.line_entered(&line, out);
            }
            _ => {
                self.line.push(byte);
                if self.stage != Stage::Password {
                    out.extend(escape_iac(&[byte]));
                }
            }
        }
    }

    fn line_entered(&mut self, line: &[u8], out: &mut Vec<u8>) {
        match self.stage {
            Stage::Login => {
                self.user = line.to_vec();
                self.stage = Stage::Password;
                out.extend_from_slice(b"Password: ");
            }
            Stage::Password => {
                if self.user == USER.as_bytes() && line == PASSWORD.as_bytes() {
                    lock(&self.observed).logins += 1;
                    self.stage = Stage::Shell;
                    out.extend_from_slice(WELCOME.as_bytes());
                    out.extend_from_slice(b"\r\n");
                    out.extend_from_slice(PROMPT.as_bytes());
                } else {
                    self.stage = Stage::Login;
                    out.extend_from_slice(b"Login incorrect\r\nlogin: ");
                }
            }
            Stage::Shell => self.command(line, out),
        }
    }

    fn command(&mut self, line: &[u8], out: &mut Vec<u8>) {
        match line {
            b"" => {}
            b"size" => {
                let size = lock(&self.observed).window_size();
                let text = size.map_or_else(
                    || "unknown".to_owned(),
                    |(cols, rows)| format!("{cols}x{rows}"),
                );
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            b"term" => {
                let term = lock(&self.observed).terminal_type.clone();
                out.extend_from_slice(term.unwrap_or_else(|| "unknown".to_owned()).as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            b"bytes" => {
                out.extend(escape_iac(&[b'<', IAC, 0, IAC, b'>']));
                out.extend_from_slice(b"\r\n");
            }
            b"crlf" => {
                out.extend_from_slice(CRLF_PAYLOAD);
                out.extend_from_slice(b"\r\n");
            }
            b"exit" => {
                out.extend_from_slice(b"logout\r\n");
                self.closing = true;
                return;
            }
            other => {
                out.extend_from_slice(b"you typed: ");
                out.extend(escape_iac(other));
                out.extend_from_slice(b"\r\n");
            }
        }
        out.extend_from_slice(PROMPT.as_bytes());
    }
}

fn lock(observed: &Mutex<Observed>) -> std::sync::MutexGuard<'_, Observed> {
    observed.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An in-process SOCKS5 proxy on a loopback port.
pub struct TestSocksProxy {
    background: Background,
    requests: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Debug for TestSocksProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestSocksProxy")
            .field("port", &self.background.port)
            .finish_non_exhaustive()
    }
}

impl TestSocksProxy {
    /// A proxy that lets anyone through.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the loopback port or starting the thread.
    pub fn start() -> io::Result<Self> {
        Self::launch(None)
    }

    /// A proxy that wants `user` and `password` (RFC 1929).
    ///
    /// # Errors
    ///
    /// Returns the error of binding the loopback port or starting the thread.
    pub fn start_with_password(user: &str, password: &str) -> io::Result<Self> {
        Self::launch(Some((user.to_owned(), password.to_owned())))
    }

    fn launch(sign_in: Option<(String, String)>) -> io::Result<Self> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&requests);
        let sign_in = Arc::new(sign_in);
        let background = Background::start("shellune-telnet-testproxy", move |socket| {
            let requests = Arc::clone(&shared);
            let sign_in = Arc::clone(&sign_in);
            async move {
                let _ = socks5(socket, sign_in.as_ref().as_ref(), &requests).await;
            }
        })?;
        Ok(Self {
            background,
            requests,
        })
    }

    /// The loopback address the proxy listens on.
    #[must_use]
    pub fn host(&self) -> &'static str {
        "127.0.0.1"
    }

    /// The port the proxy listens on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.background.port
    }

    /// The targets the proxy was asked for, as `host:port` exactly as received.
    #[must_use]
    pub fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops listening and closes every tunnel.
    pub fn stop(&mut self) {
        self.background.stop();
    }
}

async fn socks5(
    mut socket: TcpStream,
    sign_in: Option<&(String, String)>,
    requests: &Mutex<Vec<String>>,
) -> io::Result<()> {
    let mut head = [0; 2];
    socket.read_exact(&mut head).await?;
    let mut methods = vec![0; usize::from(head[1])];
    socket.read_exact(&mut methods).await?;
    if head[0] != 5 {
        return Ok(());
    }
    let wanted = if sign_in.is_some() { 2 } else { 0 };
    if !methods.contains(&wanted) {
        socket.write_all(&[5, 0xFF]).await?;
        return Ok(());
    }
    socket.write_all(&[5, wanted]).await?;
    if let Some((user, password)) = sign_in {
        let mut version = [0; 2];
        socket.read_exact(&mut version).await?;
        let mut given_user = vec![0; usize::from(version[1])];
        socket.read_exact(&mut given_user).await?;
        let mut length = [0; 1];
        socket.read_exact(&mut length).await?;
        let mut given_password = vec![0; usize::from(length[0])];
        socket.read_exact(&mut given_password).await?;
        if given_user != user.as_bytes() || given_password != password.as_bytes() {
            socket.write_all(&[1, 1]).await?;
            return Ok(());
        }
        socket.write_all(&[1, 0]).await?;
    }
    let mut request = [0; 4];
    socket.read_exact(&mut request).await?;
    let host = match request[3] {
        1 => {
            let mut address = [0; 4];
            socket.read_exact(&mut address).await?;
            Ipv4Addr::from(address).to_string()
        }
        3 => {
            let mut length = [0; 1];
            socket.read_exact(&mut length).await?;
            let mut name = vec![0; usize::from(length[0])];
            socket.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        4 => {
            let mut address = [0; 16];
            socket.read_exact(&mut address).await?;
            std::net::Ipv6Addr::from(address).to_string()
        }
        _ => return Ok(()),
    };
    let mut port = [0; 2];
    socket.read_exact(&mut port).await?;
    let port = u16::from_be_bytes(port);
    requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(format!("{host}:{port}"));
    let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)).await else {
        // Connection refused.
        socket.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Ok(());
    };
    socket.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    tokio::io::copy_bidirectional(&mut socket, &mut upstream).await?;
    Ok(())
}
