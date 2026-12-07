//! The proxy a first hop is dialled through: SOCKS5 and HTTP CONNECT (R5).
//!
//! [`dial_via_proxy`] opens a TCP connection to the proxy, asks it for a tunnel to
//! the target and hands back the tunnel as an [`IoStream`]. The SSH chain runs its
//! handshake on that stream exactly as on a direct socket; a Telnet session and the
//! window's loopback bridge for RDP/VNC use the same function.
//!
//! * SOCKS5 hands the target name to the proxy unresolved, so a name only the
//!   proxy's network knows still reaches its host (remote DNS).
//! * HTTP CONNECT is written here: one request line, an optional Basic
//!   `Proxy-Authorization`, and the status line of the answer.
//!
//! Every failure is a [`ConnectError::Proxy`] that names the proxy and the stage -
//! reaching it, signing in to it, or the proxy refusing the target. None of them
//! carries the proxy password: it is read from the [`SecretString`] only to be
//! written to the proxy socket, and the request that holds it is zeroed afterwards.

use std::time::Duration;

use base64::Engine;
use shellune_core::{ProxyConfig, ProxyKind, SecretString};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_socks::tcp::Socks5Stream;
use zeroize::Zeroizing;

use crate::error::{ConnectError, ProxyStage};

pub use crate::transport::{Cancel, IoStream};

/// The longest HTTP answer header a proxy may send before the tunnel starts.
const MAX_HTTP_HEADER: usize = 16 * 1024;

/// The longest proxy reason phrase kept in an error.
const MAX_REASON: usize = 120;

/// Opens a tunnel to `target_host:target_port` through `config`'s proxy.
///
/// `secret` is the password of the proxy user. Credentials are offered only when the
/// proxy has a user and a secret was given; a proxy that then insists on signing in
/// fails at [`ProxyStage::Auth`]. `timeout` bounds the whole exchange, from dialling
/// the proxy to its answer. Firing `cancel` stops the attempt and closes the socket.
///
/// # Errors
///
/// Returns [`ConnectError::Proxy`]:
///
/// * [`ProxyStage::Connect`] when the proxy cannot be reached, does not answer in
///   time, answers in another protocol, or the attempt was cancelled;
/// * [`ProxyStage::Auth`] when the proxy rejects the sign-in or wants one that was
///   not given;
/// * [`ProxyStage::Refused`] when the proxy will not open the connection to the
///   target, with its SOCKS5 reply code or HTTP status code.
pub async fn dial_via_proxy(
    config: &ProxyConfig,
    secret: Option<&SecretString>,
    target_host: &str,
    target_port: u16,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<IoStream, ConnectError> {
    let socket = open_tunnel(config, secret, target_host, target_port, timeout, cancel).await?;
    Ok(IoStream::new(socket))
}

/// The same tunnel as [`dial_via_proxy`], still as the proxy's TCP socket, so the
/// chain can bridge it the way it bridges a direct socket.
pub(crate) async fn open_tunnel(
    config: &ProxyConfig,
    secret: Option<&SecretString>,
    target_host: &str,
    target_port: u16,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<TcpStream, ConnectError> {
    let endpoint = config.endpoint();
    if cancel.is_cancelled() {
        return Err(cancelled(&endpoint));
    }
    let target_host = unbracket(target_host.trim());
    let work = async {
        let socket = TcpStream::connect((config.host(), config.port().get()))
            .await
            .map_err(|error| connect_failure(&endpoint, describe_io(&error)))?;
        let _ = socket.set_nodelay(true);
        let sign_in = sign_in(config, secret);
        match config.kind() {
            ProxyKind::Socks5 => socks5(socket, &endpoint, sign_in, target_host, target_port).await,
            ProxyKind::HttpConnect => {
                http_connect(socket, &endpoint, sign_in, target_host, target_port).await
            }
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled(&endpoint)),
        result = tokio::time::timeout(timeout, work) => match result {
            Ok(result) => result,
            Err(_) => Err(connect_failure(&endpoint, "the proxy did not answer in time".to_owned())),
        },
    }
}

/// The user and password the proxy is offered, when both are known.
fn sign_in<'a>(
    config: &'a ProxyConfig,
    secret: Option<&'a SecretString>,
) -> Option<(&'a str, &'a str)> {
    match (config.user(), secret) {
        (Some(user), Some(secret)) if !secret.is_empty() => Some((user, secret.expose())),
        _ => None,
    }
}

async fn socks5(
    socket: TcpStream,
    endpoint: &str,
    sign_in: Option<(&str, &str)>,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, ConnectError> {
    let target = (target_host, target_port);
    let stream = match sign_in {
        Some((user, password)) => {
            Socks5Stream::connect_with_password_and_socket(socket, target, user, password).await
        }
        None => Socks5Stream::connect_with_socket(socket, target).await,
    };
    stream
        .map(Socks5Stream::into_inner)
        .map_err(|error| socks5_failure(endpoint, &error))
}

/// Names a SOCKS5 failure by its stage. The library's messages are fixed texts and
/// reply codes; none of them repeats the user or the password.
fn socks5_failure(endpoint: &str, error: &tokio_socks::Error) -> ConnectError {
    use tokio_socks::Error;
    let refused = |code: u16| proxy(endpoint, refused_stage(code, &error.to_string()));
    match error {
        Error::Io(io) => connect_failure(endpoint, describe_io(io)),
        Error::PasswordAuthFailure(_)
        | Error::NoAcceptableAuthMethods
        | Error::AuthorizationRequired
        | Error::InvalidAuthValues(_) => proxy(endpoint, ProxyStage::Auth),
        Error::GeneralSocksServerFailure => refused(1),
        Error::ConnectionNotAllowedByRuleset => refused(2),
        Error::NetworkUnreachable => refused(3),
        Error::HostUnreachable => refused(4),
        Error::ConnectionRefused => refused(5),
        Error::TtlExpired => refused(6),
        Error::CommandNotSupported => refused(7),
        Error::AddressTypeNotSupported => refused(8),
        Error::InvalidTargetAddress(reason) => connect_failure(
            endpoint,
            format!("the host address cannot be sent to the proxy: {reason}"),
        ),
        other => connect_failure(
            endpoint,
            format!("the proxy did not answer as a SOCKS5 proxy: {other}"),
        ),
    }
}

async fn http_connect(
    mut socket: TcpStream,
    endpoint: &str,
    sign_in: Option<(&str, &str)>,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, ConnectError> {
    if target_host.is_empty()
        || target_host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/' || c == '@')
    {
        return Err(connect_failure(
            endpoint,
            "the host address cannot be sent to an HTTP proxy".to_owned(),
        ));
    }
    let authority = if target_host.contains(':') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    // The request may hold the encoded password, so it is zeroed when dropped.
    let mut request = Zeroizing::new(format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n"
    ));
    if let Some((user, password)) = sign_in {
        let credentials = Zeroizing::new(format!("{user}:{password}"));
        let encoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD.encode(credentials.as_bytes()),
        );
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(&encoded);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    socket
        .write_all(request.as_bytes())
        .await
        .map_err(|error| connect_failure(endpoint, describe_io(&error)))?;
    drop(request);

    let header = read_http_header(&mut socket, endpoint).await?;
    let (code, reason) = parse_status_line(&header).ok_or_else(|| {
        connect_failure(
            endpoint,
            "the proxy did not answer as an HTTP proxy".to_owned(),
        )
    })?;
    match code {
        200..=299 => Ok(socket),
        407 => Err(proxy(endpoint, ProxyStage::Auth)),
        _ => Err(proxy(endpoint, refused_stage(code, &reason))),
    }
}

/// Reads the answer up to and including the blank line, one byte at a time.
///
/// Nothing past the blank line is read: those bytes are the target's, and the SSH
/// server greets first, so its banner can already be waiting behind the answer.
async fn read_http_header(socket: &mut TcpStream, endpoint: &str) -> Result<Vec<u8>, ConnectError> {
    let mut header = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let read = socket
            .read(&mut byte)
            .await
            .map_err(|error| connect_failure(endpoint, describe_io(&error)))?;
        if read == 0 {
            return Err(connect_failure(
                endpoint,
                "the proxy closed the connection before answering".to_owned(),
            ));
        }
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") || header.ends_with(b"\n\n") {
            return Ok(header);
        }
        if header.len() >= MAX_HTTP_HEADER {
            return Err(connect_failure(
                endpoint,
                "the proxy's answer was too long to be an HTTP proxy answer".to_owned(),
            ));
        }
    }
}

/// `HTTP/1.x CODE reason` into the code and the reason phrase.
fn parse_status_line(header: &[u8]) -> Option<(u16, String)> {
    let line_end = header
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(header.len());
    let line = std::str::from_utf8(&header[..line_end]).ok()?.trim_end();
    let mut parts = line.splitn(3, ' ');
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    let code = parts.next()?;
    if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let code = code.parse().ok()?;
    let reason = parts.next().unwrap_or("").trim().to_owned();
    Some((code, reason))
}

fn refused_stage(code: u16, reason: &str) -> ProxyStage {
    let mut reason: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_REASON)
        .collect();
    if reason.trim().is_empty() {
        reason = "no reason given".to_owned();
    }
    ProxyStage::Refused { code, reason }
}

fn proxy(endpoint: &str, stage: ProxyStage) -> ConnectError {
    ConnectError::Proxy {
        proxy: endpoint.to_owned(),
        stage,
    }
}

fn connect_failure(endpoint: &str, reason: String) -> ConnectError {
    proxy(endpoint, ProxyStage::Connect { reason })
}

fn cancelled(endpoint: &str) -> ConnectError {
    connect_failure(endpoint, "the attempt was cancelled".to_owned())
}

/// The operating system's words, with the two common cases said plainly.
fn describe_io(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::ConnectionRefused => "the proxy refused the connection".to_owned(),
        std::io::ErrorKind::TimedOut => "the proxy did not answer in time".to_owned(),
        _ => error.to_string(),
    }
}

/// `[::1]` as typed in an address field, into the bare literal a proxy expects.
fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

#[cfg(test)]
pub(crate) mod test_proxy {
    //! In-process SOCKS5 and HTTP CONNECT proxies for the tests.
    //!
    //! Each one accepts connections until it is stopped, checks the sign-in it was
    //! given, connects to whatever target the client names and copies bytes both
    //! ways. It records the target names it was asked for, so a test can see that a
    //! name was handed over unresolved.

    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    /// What the test proxy speaks.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Kind {
        Socks5,
        Http,
    }

    /// A running test proxy.
    pub(crate) struct TestProxy {
        pub(crate) port: u16,
        pub(crate) requested: Arc<Mutex<Vec<String>>>,
        /// Raw `Proxy-Authorization` values the HTTP proxy saw.
        pub(crate) authorizations: Arc<Mutex<Vec<String>>>,
        task: JoinHandle<()>,
    }

    impl TestProxy {
        /// Starts a proxy on the current runtime. `credentials` is the user and the
        /// password it requires, or `None` for one that accepts anyone.
        pub(crate) async fn start(kind: Kind, credentials: Option<(&str, &str)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
            let port = listener.local_addr().expect("proxy address").port();
            let requested = Arc::new(Mutex::new(Vec::new()));
            let authorizations = Arc::new(Mutex::new(Vec::new()));
            let credentials =
                credentials.map(|(user, password)| (user.to_owned(), password.to_owned()));
            let seen = Arc::clone(&requested);
            let seen_auth = Arc::clone(&authorizations);
            let task = tokio::spawn(async move {
                loop {
                    let Ok((client, _)) = listener.accept().await else {
                        return;
                    };
                    let credentials = credentials.clone();
                    let seen = Arc::clone(&seen);
                    let seen_auth = Arc::clone(&seen_auth);
                    tokio::spawn(async move {
                        let _ = match kind {
                            Kind::Socks5 => serve_socks5(client, credentials, seen).await,
                            Kind::Http => serve_http(client, credentials, seen, seen_auth).await,
                        };
                    });
                }
            });
            Self {
                port,
                requested,
                authorizations,
                task,
            }
        }

        /// Stops accepting. A later dial to the port is refused.
        pub(crate) fn stop(self) {
            self.task.abort();
        }
    }

    impl Drop for TestProxy {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn serve_socks5(
        mut client: TcpStream,
        credentials: Option<(String, String)>,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> std::io::Result<()> {
        let mut head = [0u8; 2];
        client.read_exact(&mut head).await?;
        let mut methods = vec![0u8; usize::from(head[1])];
        client.read_exact(&mut methods).await?;
        if let Some((user, password)) = credentials {
            if !methods.contains(&2) {
                client.write_all(&[5, 0xff]).await?;
                return Ok(());
            }
            client.write_all(&[5, 2]).await?;
            let mut version_and_len = [0u8; 2];
            client.read_exact(&mut version_and_len).await?;
            let mut got_user = vec![0u8; usize::from(version_and_len[1])];
            client.read_exact(&mut got_user).await?;
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut got_password = vec![0u8; usize::from(len[0])];
            client.read_exact(&mut got_password).await?;
            if got_user != user.as_bytes() || got_password != password.as_bytes() {
                client.write_all(&[1, 1]).await?;
                return Ok(());
            }
            client.write_all(&[1, 0]).await?;
        } else {
            client.write_all(&[5, 0]).await?;
        }
        let mut request = [0u8; 4];
        client.read_exact(&mut request).await?;
        let host = match request[3] {
            1 => {
                let mut octets = [0u8; 4];
                client.read_exact(&mut octets).await?;
                std::net::Ipv4Addr::from(octets).to_string()
            }
            3 => {
                let mut len = [0u8; 1];
                client.read_exact(&mut len).await?;
                let mut name = vec![0u8; usize::from(len[0])];
                client.read_exact(&mut name).await?;
                String::from_utf8_lossy(&name).into_owned()
            }
            4 => {
                let mut octets = [0u8; 16];
                client.read_exact(&mut octets).await?;
                std::net::Ipv6Addr::from(octets).to_string()
            }
            _ => return Ok(()),
        };
        let mut port = [0u8; 2];
        client.read_exact(&mut port).await?;
        let port = u16::from_be_bytes(port);
        seen.lock()
            .expect("record")
            .push(format!("{}:{host}:{port}", request[3]));
        let reachable = if host == "localhost.proxy.test" {
            "127.0.0.1".to_owned()
        } else {
            host
        };
        match TcpStream::connect((reachable.as_str(), port)).await {
            Ok(mut upstream) => {
                client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            }
            Err(_) => {
                client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            }
        }
        Ok(())
    }

    async fn serve_http(
        mut client: TcpStream,
        credentials: Option<(String, String)>,
        seen: Arc<Mutex<Vec<String>>>,
        seen_auth: Arc<Mutex<Vec<String>>>,
    ) -> std::io::Result<()> {
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            if client.read(&mut byte).await? == 0 {
                return Ok(());
            }
            header.push(byte[0]);
        }
        let text = String::from_utf8_lossy(&header).into_owned();
        let mut lines = text.split("\r\n");
        let request_line = lines.next().unwrap_or_default();
        let authority = request_line
            .strip_prefix("CONNECT ")
            .and_then(|rest| rest.strip_suffix(" HTTP/1.1"))
            .unwrap_or_default()
            .to_owned();
        let authorization = lines
            .find_map(|line| line.strip_prefix("Proxy-Authorization: "))
            .map(str::to_owned);
        if let Some(value) = &authorization {
            seen_auth.lock().expect("record").push(value.clone());
        }
        if let Some((user, password)) = credentials {
            use base64::Engine;
            let expected = format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
            );
            if authorization.as_deref() != Some(expected.as_str()) {
                client
                    .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\n\r\n")
                    .await?;
                return Ok(());
            }
        }
        seen.lock().expect("record").push(authority.clone());
        if authority.starts_with("forbidden.test:") {
            client
                .write_all(b"HTTP/1.1 403 Forbidden by policy\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return Ok(());
        }
        let (host, port) = authority
            .rsplit_once(':')
            .map(|(host, port)| {
                (
                    host.trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_owned(),
                    port.parse::<u16>().unwrap_or(0),
                )
            })
            .unwrap_or_default();
        match TcpStream::connect((host.as_str(), port)).await {
            Ok(mut upstream) => {
                client
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await?;
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            }
            Err(_) => {
                client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::test_proxy::{Kind, TestProxy};
    use super::*;

    const PROXY_PASSWORD: &str = "pr0xy-s3cret-hunter2";

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime")
    }

    fn config(kind: ProxyKind, port: u16, user: Option<&str>) -> ProxyConfig {
        let config = ProxyConfig::new(kind, "127.0.0.1", u32::from(port)).expect("valid proxy");
        match user {
            Some(user) => config.with_sign_in(user, None).expect("valid user"),
            None => config,
        }
    }

    /// An echo server the tunnels are pointed at.
    async fn echo() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind echo");
        let port = listener.local_addr().expect("echo address").port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut read, mut write) = socket.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        port
    }

    async fn round_trip(mut stream: IoStream) {
        stream
            .write_all(b"ping through the proxy")
            .await
            .expect("write");
        let mut back = [0u8; 22];
        stream.read_exact(&mut back).await.expect("read");
        assert_eq!(&back, b"ping through the proxy");
    }

    fn rendered(error: &ConnectError) -> String {
        format!("{error} {error:?} {}", error.next_step())
    }

    #[test]
    fn socks5_and_http_connect_tunnel_bytes_to_the_target() {
        let runtime = runtime();
        runtime.block_on(async {
            let target = echo().await;
            for kind in [Kind::Socks5, Kind::Http] {
                let proxy = TestProxy::start(kind, None).await;
                let proxy_kind = match kind {
                    Kind::Socks5 => ProxyKind::Socks5,
                    Kind::Http => ProxyKind::HttpConnect,
                };
                let stream = dial_via_proxy(
                    &config(proxy_kind, proxy.port, None),
                    None,
                    "127.0.0.1",
                    target,
                    Duration::from_secs(5),
                    &Cancel::new(),
                )
                .await
                .unwrap_or_else(|error| panic!("{kind:?} tunnel: {error}"));
                round_trip(stream).await;
            }
        });
    }

    #[test]
    fn socks5_hands_the_target_name_to_the_proxy_unresolved() {
        let runtime = runtime();
        runtime.block_on(async {
            let target = echo().await;
            let proxy = TestProxy::start(Kind::Socks5, None).await;
            let stream = dial_via_proxy(
                &config(ProxyKind::Socks5, proxy.port, None),
                None,
                "localhost.proxy.test",
                target,
                Duration::from_secs(5),
                &Cancel::new(),
            )
            .await
            .expect("a name only the proxy knows still reaches the target");
            round_trip(stream).await;
            let requested = proxy.requested.lock().expect("record").clone();
            assert_eq!(
                requested,
                vec![format!("3:localhost.proxy.test:{target}")],
                "the name travels as a SOCKS5 domain (type 3), not as a resolved address"
            );
        });
    }

    #[test]
    fn signing_in_with_the_right_password_succeeds_for_both_kinds() {
        let runtime = runtime();
        runtime.block_on(async {
            let target = echo().await;
            let secret = SecretString::new(PROXY_PASSWORD);
            for (kind, proxy_kind) in [
                (Kind::Socks5, ProxyKind::Socks5),
                (Kind::Http, ProxyKind::HttpConnect),
            ] {
                let proxy = TestProxy::start(kind, Some(("alice", PROXY_PASSWORD))).await;
                let stream = dial_via_proxy(
                    &config(proxy_kind, proxy.port, Some("alice")),
                    Some(&secret),
                    "127.0.0.1",
                    target,
                    Duration::from_secs(5),
                    &Cancel::new(),
                )
                .await
                .unwrap_or_else(|error| panic!("{kind:?} sign-in: {error}"));
                round_trip(stream).await;
            }
        });
    }

    #[test]
    fn a_wrong_or_missing_password_fails_at_the_auth_stage_without_the_password() {
        let runtime = runtime();
        runtime.block_on(async {
            let target = echo().await;
            let wrong = SecretString::new(PROXY_PASSWORD);
            for (kind, proxy_kind) in [
                (Kind::Socks5, ProxyKind::Socks5),
                (Kind::Http, ProxyKind::HttpConnect),
            ] {
                let proxy = TestProxy::start(kind, Some(("alice", "the-real-one"))).await;
                for secret in [Some(&wrong), None] {
                    let error = dial_via_proxy(
                        &config(proxy_kind, proxy.port, Some("alice")),
                        secret,
                        "127.0.0.1",
                        target,
                        Duration::from_secs(5),
                        &Cancel::new(),
                    )
                    .await
                    .expect_err("the proxy refuses the sign-in");
                    assert_eq!(
                        error.proxy_stage(),
                        Some(&ProxyStage::Auth),
                        "{kind:?}: {error:?}"
                    );
                    let text = rendered(&error);
                    assert!(!text.contains(PROXY_PASSWORD), "{text}");
                    assert!(!text.contains("the-real-one"), "{text}");
                    assert!(
                        text.contains(&format!("127.0.0.1:{}", proxy.port)),
                        "{text}"
                    );
                    assert!(!error.is_sign_in(), "the target's sign-in was never tried");
                }
            }
        });
    }

    #[test]
    fn a_stopped_proxy_fails_at_the_connect_stage() {
        let runtime = runtime();
        runtime.block_on(async {
            for (kind, proxy_kind) in [
                (Kind::Socks5, ProxyKind::Socks5),
                (Kind::Http, ProxyKind::HttpConnect),
            ] {
                let proxy = TestProxy::start(kind, None).await;
                let port = proxy.port;
                proxy.stop();
                // Let the aborted listener close before dialling its port.
                tokio::time::sleep(Duration::from_millis(50)).await;
                let error = dial_via_proxy(
                    &config(proxy_kind, port, None),
                    None,
                    "127.0.0.1",
                    22,
                    Duration::from_secs(5),
                    &Cancel::new(),
                )
                .await
                .expect_err("nothing listens");
                assert!(
                    matches!(error.proxy_stage(), Some(ProxyStage::Connect { .. })),
                    "{kind:?}: {error:?}"
                );
                assert!(error.is_transport_failure());
            }
        });
    }

    #[test]
    fn a_target_the_proxy_will_not_reach_is_refused_with_its_code() {
        let runtime = runtime();
        runtime.block_on(async {
            // A port nothing listens on: the SOCKS5 proxy answers "connection refused".
            let closed = std::net::TcpListener::bind("127.0.0.1:0")
                .expect("reserve")
                .local_addr()
                .expect("address")
                .port();
            let socks = TestProxy::start(Kind::Socks5, None).await;
            let error = dial_via_proxy(
                &config(ProxyKind::Socks5, socks.port, None),
                None,
                "127.0.0.1",
                closed,
                Duration::from_secs(5),
                &Cancel::new(),
            )
            .await
            .expect_err("the target is closed");
            assert!(
                matches!(
                    error.proxy_stage(),
                    Some(ProxyStage::Refused { code: 5, .. })
                ),
                "{error:?}"
            );

            let http = TestProxy::start(Kind::Http, None).await;
            let error = dial_via_proxy(
                &config(ProxyKind::HttpConnect, http.port, None),
                None,
                "forbidden.test",
                22,
                Duration::from_secs(5),
                &Cancel::new(),
            )
            .await
            .expect_err("the proxy's policy forbids it");
            match error.proxy_stage() {
                Some(ProxyStage::Refused { code, reason }) => {
                    assert_eq!(*code, 403);
                    assert_eq!(reason, "Forbidden by policy");
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
        });
    }

    #[test]
    fn a_silent_proxy_times_out_and_a_cancel_stops_the_attempt() {
        let runtime = runtime();
        runtime.block_on(async {
            // Accepts and never answers.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let port = listener.local_addr().expect("address").port();
            let held = tokio::spawn(async move {
                let mut sockets = Vec::new();
                while let Ok((socket, _)) = listener.accept().await {
                    sockets.push(socket);
                }
            });
            let started = std::time::Instant::now();
            let error = dial_via_proxy(
                &config(ProxyKind::HttpConnect, port, None),
                None,
                "127.0.0.1",
                22,
                Duration::from_millis(300),
                &Cancel::new(),
            )
            .await
            .expect_err("the proxy never answers");
            assert!(started.elapsed() < Duration::from_secs(3));
            assert!(
                matches!(error.proxy_stage(), Some(ProxyStage::Connect { reason }) if reason.contains("in time")),
                "{error:?}"
            );

            let cancel = Cancel::new();
            let firing = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                firing.fire();
            });
            let started = std::time::Instant::now();
            let error = dial_via_proxy(
                &config(ProxyKind::Socks5, port, None),
                None,
                "127.0.0.1",
                22,
                Duration::from_secs(30),
                &cancel,
            )
            .await
            .expect_err("cancelled");
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(
                matches!(error.proxy_stage(), Some(ProxyStage::Connect { reason }) if reason.contains("cancelled")),
                "{error:?}"
            );
            held.abort();
        });
    }

    #[test]
    fn http_connect_sends_basic_sign_in_and_brackets_an_ipv6_target() {
        let runtime = runtime();
        runtime.block_on(async {
            let proxy = TestProxy::start(Kind::Http, None).await;
            let secret = SecretString::new(PROXY_PASSWORD);
            // No IPv6 listener is needed: the proxy answers 502 and the request is what
            // is checked.
            let error = dial_via_proxy(
                &config(ProxyKind::HttpConnect, proxy.port, Some("alice")),
                Some(&secret),
                "[::1]",
                9,
                Duration::from_secs(5),
                &Cancel::new(),
            )
            .await;
            let requested = proxy.requested.lock().expect("record").clone();
            assert_eq!(requested, vec!["[::1]:9".to_owned()]);
            let authorizations = proxy.authorizations.lock().expect("record").clone();
            let expected =
                base64::engine::general_purpose::STANDARD.encode(format!("alice:{PROXY_PASSWORD}"));
            assert_eq!(authorizations, vec![format!("Basic {expected}")]);
            if let Err(error) = error {
                assert!(!rendered(&error).contains(PROXY_PASSWORD));
                assert!(!rendered(&error).contains(&expected));
            }
        });
    }

    #[test]
    fn an_http_target_with_header_breaking_characters_is_not_sent() {
        let runtime = runtime();
        runtime.block_on(async {
            let proxy = TestProxy::start(Kind::Http, None).await;
            let error = dial_via_proxy(
                &config(ProxyKind::HttpConnect, proxy.port, None),
                None,
                "evil\r\nX-Injected: 1",
                22,
                Duration::from_secs(5),
                &Cancel::new(),
            )
            .await
            .expect_err("refused before sending");
            assert!(
                matches!(error.proxy_stage(), Some(ProxyStage::Connect { .. })),
                "{error:?}"
            );
            assert!(proxy.requested.lock().expect("record").is_empty());
        });
    }

    #[test]
    fn a_status_line_is_parsed_and_garbage_is_not() {
        assert_eq!(
            parse_status_line(b"HTTP/1.1 200 Connection established\r\n\r\n"),
            Some((200, "Connection established".to_owned()))
        );
        assert_eq!(
            parse_status_line(b"HTTP/1.0 407\r\n\r\n"),
            Some((407, String::new()))
        );
        assert_eq!(parse_status_line(b"SSH-2.0-OpenSSH_9.6\r\n\r\n"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 20x OK\r\n\r\n"), None);
    }
}
