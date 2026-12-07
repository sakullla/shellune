//! A Telnet terminal session over any byte stream.
//!
//! [`TelnetSession`] has the shape of the SSH crate's remote session, so a pane runs
//! it the same way: [`TelnetSession::try_write`] queues typed bytes against the shared
//! input budget without blocking, [`TelnetSession::drain`] returns a bounded batch of
//! [`TelnetEvent`]s, [`TelnetSession::output_ready`] wakes the consumer and
//! [`TelnetSession::resize`] reports the new window size (NAWS). The bytes a pane gets
//! are the remote end's terminal output with the protocol already taken out, so a
//! session log and an in-band file transfer see exactly what a shell printed.
//!
//! The connection runs on its own thread. It reaches the endpoint along a [`Route`]:
//! straight over TCP, through the host's proxy with the SSH crate's
//! [`dial_via_proxy`], or over a stream the caller already opened, such as a
//! forwarded channel of an SSH jump chain.

use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use shellune_core::io_budget::{InputBudget, InputChunk};
use shellune_core::{ProxyConfig, SecretString};
use shellune_ssh::ConnectError;
use shellune_ssh::proxy::dial_via_proxy;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub use shellune_ssh::PtySize;
pub use shellune_ssh::proxy::{Cancel, IoStream};

use crate::output::{self, OutputReady};
use crate::protocol::Protocol;

/// How long reaching the endpoint (and the proxy on the way) may take.
pub const CONNECT_TIMEOUT: Duration = shellune_ssh::CONNECT_TIMEOUT;

/// The size of one socket read.
const READ_BUFFER: usize = 16 * 1024;

/// How the connection reaches the Telnet endpoint.
#[derive(Debug)]
pub enum Route {
    /// A TCP connection to the endpoint itself.
    Direct,
    /// A tunnel through the host's SOCKS5 or HTTP CONNECT proxy (R5).
    Proxy {
        /// The proxy, as saved on the host.
        config: ProxyConfig,
        /// The proxy user's password, read from the vault for this attempt.
        secret: Option<SecretString>,
    },
    /// A stream the caller already opened, for example a `direct-tcpip` channel or a
    /// local forward through an SSH jump chain.
    Stream(IoStream),
}

/// Everything one Telnet connection attempt needs.
#[derive(Debug)]
pub struct ConnectRequest {
    host: String,
    port: u16,
    route: Route,
    size: PtySize,
    timeout: Duration,
}

impl ConnectRequest {
    /// A direct connection to `host:port` with a terminal of `size`.
    #[must_use]
    pub fn new(host: impl Into<String>, port: u16, size: PtySize) -> Self {
        Self {
            host: host.into().trim().to_owned(),
            port,
            route: Route::Direct,
            size: size.clamped(),
            timeout: CONNECT_TIMEOUT,
        }
    }

    /// The same endpoint reached through `config`'s proxy; `secret` is the proxy
    /// user's password when the proxy signs in.
    #[must_use]
    pub fn with_proxy(mut self, config: ProxyConfig, secret: Option<SecretString>) -> Self {
        self.route = Route::Proxy { config, secret };
        self
    }

    /// The same endpoint reached over a stream that is already open. `host` and
    /// `port` then only name the endpoint in messages.
    #[must_use]
    pub fn over_stream(mut self, stream: IoStream) -> Self {
        self.route = Route::Stream(stream);
        self
    }

    /// Bounds reaching the endpoint (or the proxy) by `timeout` instead of
    /// [`CONNECT_TIMEOUT`].
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// `host:port` of the endpoint, for messages.
    #[must_use]
    pub fn target(&self) -> String {
        target_label(&self.host, self.port)
    }

    /// How the endpoint is reached.
    #[must_use]
    pub fn route(&self) -> &Route {
        &self.route
    }
}

/// Something that happened on the way to, or inside, a Telnet session.
#[derive(Debug)]
pub enum TelnetEvent {
    /// The byte stream to the endpoint is open and negotiation has started.
    Connected,
    /// Terminal output, with every Telnet command already taken out.
    Data(Vec<u8>),
    /// The remote end closed the connection.
    Exited,
    /// A live session stopped because reading or writing the connection failed.
    Lost {
        /// What the system reported.
        reason: String,
    },
    /// The endpoint (or the proxy on the way) could not be reached.
    Failed(ConnectError),
}

/// What the window tells the connection thread.
enum Command {
    Write(InputChunk),
    Resize(PtySize),
    Close,
}

/// A Telnet session, from dialling to the last byte.
pub struct TelnetSession {
    input_budget: InputBudget,
    commands: UnboundedSender<Command>,
    events: output::Receiver<TelnetEvent>,
    size: PtySize,
    closed: bool,
    stop: Cancel,
    target: String,
}

impl std::fmt::Debug for TelnetSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TelnetSession")
            .field("target", &self.target)
            .field("size", &self.size)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl TelnetSession {
    /// Starts connecting on a background thread.
    ///
    /// Returns at once; the attempt reports through [`TelnetSession::drain`], first
    /// [`TelnetEvent::Connected`] or [`TelnetEvent::Failed`].
    #[must_use]
    pub fn connect(request: ConnectRequest) -> Self {
        let (commands, command_rx) = unbounded_channel();
        let (events, event_rx) = output::channel();
        let stop = Cancel::new();
        let size = request.size;
        let target = request.target();
        let worker_stop = stop.clone();
        let failure = events.clone();
        let spawned = thread::Builder::new()
            .name("shellune-telnet".to_owned())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime.block_on(run(request, command_rx, events, worker_stop)),
                    Err(error) => {
                        let _ = events.send(TelnetEvent::Failed(ConnectError::Unreachable {
                            reason: format!("the Telnet runtime could not be started: {error}"),
                        }));
                    }
                }
            });
        if let Err(error) = spawned {
            let _ = failure.send(TelnetEvent::Failed(ConnectError::Unreachable {
                reason: format!("the Telnet thread could not be started: {error}"),
            }));
        }
        Self {
            input_budget: InputBudget::default(),
            commands,
            events: event_rx,
            size,
            closed: false,
            stop,
            target,
        }
    }

    /// `host:port` of the endpoint.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Sends typed bytes, failing when they could not be queued.
    ///
    /// # Errors
    ///
    /// Returns the reason when the session is closed or the input budget is full.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.try_write(bytes)? {
            Ok(())
        } else {
            Err("terminal input buffer is full; input was not sent".to_owned())
        }
    }

    /// Queues typed bytes without blocking. `Ok(false)` means the whole write was
    /// refused because the input budget is full.
    ///
    /// # Errors
    ///
    /// Returns the reason when the session is closed.
    pub fn try_write(&mut self, bytes: &[u8]) -> Result<bool, String> {
        if self.closed || self.commands.is_closed() {
            return Err("the Telnet connection is no longer open".to_owned());
        }
        if bytes.is_empty() {
            return Ok(true);
        }
        let Some(chunk) = self.input_budget.reserve(bytes) else {
            return Ok(false);
        };
        self.commands
            .send(Command::Write(chunk))
            .map(|()| true)
            .map_err(|_| "the Telnet connection is no longer open".to_owned())
    }

    /// Tells the remote end the window changed size (NAWS, once it agreed to it).
    ///
    /// # Errors
    ///
    /// Returns the reason when the session is closed.
    pub fn resize(&mut self, size: PtySize) -> Result<(), String> {
        let size = size.clamped();
        if size.cols == self.size.cols && size.rows == self.size.rows {
            self.size = size;
            return Ok(());
        }
        self.size = size;
        self.commands
            .send(Command::Resize(size))
            .map_err(|_| "the Telnet connection is no longer open".to_owned())
    }

    /// The size the remote end was last told about.
    #[must_use]
    pub fn size(&self) -> PtySize {
        self.size
    }

    /// A wakeup for the pane consuming this session's events.
    #[must_use]
    pub fn output_ready(&self) -> OutputReady {
        self.events.output_ready()
    }

    /// A bounded batch of pending events; poll again for the rest.
    pub fn drain(&mut self) -> Vec<TelnetEvent> {
        self.events.drain()
    }

    /// Ends the session, or the attempt to open it. Best effort and idempotent.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.commands.send(Command::Close);
        self.stop.fire();
    }

    /// Whether [`TelnetSession::close`] was called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

impl Drop for TelnetSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// `host:port`, with an IPv6 literal in brackets.
fn target_label(host: &str, port: u16) -> String {
    let host = unbracket(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// `[::1]` as typed in an address field, as the bare literal a socket takes.
fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

/// Opens a TCP connection to `host:port` within `timeout`.
///
/// # Errors
///
/// [`ConnectError::Refused`] when the endpoint refused, [`ConnectError::TimedOut`]
/// when it did not answer in time and [`ConnectError::Unreachable`] otherwise,
/// including when `cancel` fired.
pub async fn dial_direct(
    host: &str,
    port: u16,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<IoStream, ConnectError> {
    let target = target_label(host, port);
    let connect = TcpStream::connect((unbracket(host), port));
    let socket = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            return Err(ConnectError::Unreachable {
                reason: "the attempt was cancelled".to_owned(),
            });
        }
        result = tokio::time::timeout(timeout, connect) => match result {
            Err(_) => return Err(ConnectError::TimedOut { target }),
            Ok(Err(error)) => return Err(dial_failure(target, &error)),
            Ok(Ok(socket)) => socket,
        },
    };
    let _ = socket.set_nodelay(true);
    Ok(IoStream::new(socket))
}

fn dial_failure(target: String, error: &std::io::Error) -> ConnectError {
    match error.kind() {
        std::io::ErrorKind::ConnectionRefused => ConnectError::Refused { target },
        std::io::ErrorKind::TimedOut => ConnectError::TimedOut { target },
        _ => ConnectError::Unreachable {
            reason: format!("{target}: {error}"),
        },
    }
}

/// Opens the byte stream `route` describes.
///
/// # Errors
///
/// What [`dial_direct`] or [`dial_via_proxy`] returns.
pub async fn open_route(
    route: Route,
    host: &str,
    port: u16,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<IoStream, ConnectError> {
    match route {
        Route::Direct => dial_direct(host, port, timeout, cancel).await,
        Route::Proxy { config, secret } => {
            dial_via_proxy(&config, secret.as_ref(), host, port, timeout, cancel).await
        }
        Route::Stream(stream) => Ok(stream),
    }
}

/// How the connection ended.
enum End {
    /// The window closed the session or stopped reading; nothing more to report.
    Closed,
    /// The remote end closed the connection.
    Eof,
    /// Reading or writing failed.
    Failed(String),
}

async fn run(
    request: ConnectRequest,
    commands: UnboundedReceiver<Command>,
    events: output::Sender<TelnetEvent>,
    stop: Cancel,
) {
    let ConnectRequest {
        host,
        port,
        route,
        size,
        timeout,
    } = request;
    let stream = tokio::select! {
        biased;
        () = stop.cancelled() => return,
        stream = open_route(route, &host, port, timeout, &stop) => stream,
    };
    let stream = match stream {
        Ok(stream) => stream,
        Err(error) => {
            let _ = events.send(TelnetEvent::Failed(error));
            return;
        }
    };
    if events.send(TelnetEvent::Connected).is_err() {
        return;
    }
    let end = tokio::select! {
        biased;
        () = stop.cancelled() => End::Closed,
        end = drive(stream, size, commands, &events) => end,
    };
    let _ = match end {
        End::Closed => Ok(()),
        End::Eof => events.send(TelnetEvent::Exited),
        End::Failed(reason) => events.send(TelnetEvent::Lost { reason }),
    };
}

/// Runs a live connection: the remote end's bytes go through the protocol to the
/// pane, and typed bytes, resizes and negotiation answers go out in order.
async fn drive<S>(
    stream: S,
    size: PtySize,
    commands: UnboundedReceiver<Command>,
    events: &output::Sender<TelnetEvent>,
) -> End
where
    S: AsyncRead + AsyncWrite,
{
    let protocol = Mutex::new(Protocol::new(dimension(size.cols), dimension(size.rows)));
    let opening = lock(&protocol).start();
    let (reader, writer) = tokio::io::split(stream);
    let (answers, answer_rx) = unbounded_channel::<Vec<u8>>();
    // Reading and writing run side by side, so a remote end that waits for its
    // output to be read never blocks typed input, and the other way round.
    tokio::select! {
        end = read_loop(reader, &protocol, &answers, events) => end,
        end = write_loop(writer, &protocol, opening, commands, answer_rx) => end,
    }
}

async fn read_loop<R>(
    mut reader: R,
    protocol: &Mutex<Protocol>,
    answers: &UnboundedSender<Vec<u8>>,
    events: &output::Sender<TelnetEvent>,
) -> End
where
    R: AsyncRead + Unpin,
{
    let mut buffer = vec![0; READ_BUFFER];
    let mut data = Vec::with_capacity(READ_BUFFER);
    let mut reply = Vec::new();
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) => return End::Eof,
            Ok(read) => read,
            Err(error) => return End::Failed(error.to_string()),
        };
        data.clear();
        reply.clear();
        lock(protocol).receive(&buffer[..read], &mut data, &mut reply);
        if !reply.is_empty() && answers.send(std::mem::take(&mut reply)).is_err() {
            return End::Closed;
        }
        if !data.is_empty() && events.data(&data, TelnetEvent::Data).await.is_err() {
            return End::Closed;
        }
    }
}

async fn write_loop<W>(
    mut writer: W,
    protocol: &Mutex<Protocol>,
    opening: Vec<u8>,
    mut commands: UnboundedReceiver<Command>,
    mut answers: UnboundedReceiver<Vec<u8>>,
) -> End
where
    W: AsyncWrite + Unpin,
{
    let failed = |error: std::io::Error| End::Failed(error.to_string());
    if let Err(error) = write_all(&mut writer, &opening).await {
        return failed(error);
    }
    let mut wire = Vec::new();
    loop {
        tokio::select! {
            biased;
            // Negotiation answers first: they are owed for bytes already read.
            Some(answer) = answers.recv() => {
                if let Err(error) = write_all(&mut writer, &answer).await {
                    return failed(error);
                }
            }
            command = commands.recv() => match command {
                Some(Command::Write(chunk)) => {
                    wire.clear();
                    lock(protocol).encode(&chunk.bytes, &mut wire);
                    if let Err(error) = write_all(&mut writer, &wire).await {
                        return failed(error);
                    }
                    // The reservation lasts until the bytes are on the wire.
                    drop(chunk);
                }
                Some(Command::Resize(size)) => {
                    let report = lock(protocol).resize(dimension(size.cols), dimension(size.rows));
                    if !report.is_empty()
                        && let Err(error) = write_all(&mut writer, &report).await
                    {
                        return failed(error);
                    }
                }
                Some(Command::Close) | None => {
                    let _ = writer.shutdown().await;
                    return End::Closed;
                }
            },
        }
    }
}

async fn write_all<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    writer.write_all(bytes).await?;
    writer.flush().await
}

/// A protocol lock that a panic elsewhere cannot poison for good: the state is a
/// set of plain flags that stay consistent between calls.
fn lock(protocol: &Mutex<Protocol>) -> std::sync::MutexGuard<'_, Protocol> {
    protocol.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A terminal dimension as NAWS carries it.
fn dimension(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}
