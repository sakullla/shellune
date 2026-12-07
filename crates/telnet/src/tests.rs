//! Sessions against the in-process Telnet server and SOCKS5 proxy.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use shellune_core::{ProxyConfig, ProxyKind, SecretString};
use shellune_ssh::{ConnectError, ProxyStage};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::command::IAC;
use crate::option::{BINARY, ECHO, NAWS, SUPPRESS_GO_AHEAD, TERMINAL_TYPE};
use crate::testserver::{
    BinaryMode, CRLF_PAYLOAD, PASSWORD, PROMPT, TestServer, TestSocksProxy, USER, WELCOME,
};
use crate::{ConnectRequest, IoStream, PtySize, TelnetEvent, TelnetSession};

const WAIT: Duration = Duration::from_secs(10);

/// What a pane would have seen of a session.
struct Pane {
    session: TelnetSession,
    output: Vec<u8>,
    connected: bool,
    exited: bool,
    lost: Option<String>,
    failed: Option<ConnectError>,
}

impl Pane {
    fn open(request: ConnectRequest) -> Self {
        Self {
            session: TelnetSession::connect(request),
            output: Vec::new(),
            connected: false,
            exited: false,
            lost: None,
            failed: None,
        }
    }

    fn pump(&mut self) {
        for event in self.session.drain() {
            match event {
                TelnetEvent::Connected => self.connected = true,
                TelnetEvent::Data(bytes) => self.output.extend(bytes),
                TelnetEvent::Exited => self.exited = true,
                TelnetEvent::Lost { reason } => self.lost = Some(reason),
                TelnetEvent::Failed(error) => self.failed = Some(error),
            }
        }
    }

    fn wait(&mut self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.pump();
            if condition(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; output so far: {:?}, failed: {:?}, lost: {:?}",
                String::from_utf8_lossy(&self.output),
                self.failed,
                self.lost,
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for(&mut self, text: &[u8]) {
        let what = format!("{:?}", String::from_utf8_lossy(text));
        self.wait(&what, |pane| contains(&pane.output, text));
    }

    fn type_line(&mut self, line: &[u8]) {
        let mut bytes = line.to_vec();
        bytes.push(b'\r');
        self.session.write(&bytes).unwrap();
    }

    fn log_in(&mut self) {
        self.wait_for(b"login: ");
        self.type_line(USER.as_bytes());
        self.wait_for(b"Password: ");
        self.type_line(PASSWORD.as_bytes());
        self.wait_for(WELCOME.as_bytes());
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn direct(server: &TestServer, size: PtySize) -> ConnectRequest {
    ConnectRequest::new(server.host(), server.port(), size)
}

#[test]
fn options_are_negotiated_and_the_terminal_type_is_xterm_256color() {
    let server = TestServer::start_without_login().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::new(100, 30)));
    pane.wait_for(PROMPT.as_bytes());
    assert!(pane.connected);
    assert!(
        server.wait_until(WAIT, |seen| {
            seen.terminal_type.as_deref() == Some("xterm-256color")
                && seen.window_size() == Some((100, 30))
        }),
        "{:?}",
        server.observed()
    );
    let seen = server.observed();
    for option in [TERMINAL_TYPE, NAWS, SUPPRESS_GO_AHEAD, BINARY] {
        assert!(
            seen.client_will.contains(&option),
            "WILL {option}: {seen:?}"
        );
    }
    for option in [ECHO, SUPPRESS_GO_AHEAD, BINARY] {
        assert!(seen.client_do.contains(&option), "DO {option}: {seen:?}");
    }
    assert!(seen.client_refused.is_empty(), "{seen:?}");
    // The negotiation never reaches the terminal.
    assert_eq!(pane.output, PROMPT.as_bytes());
    // The terminal type was only reported once, so the options did not loop.
    assert_eq!(
        seen.client_will
            .iter()
            .filter(|&&o| o == TERMINAL_TYPE)
            .count(),
        1
    );
}

#[test]
fn a_login_prompt_is_answered_and_the_password_is_not_echoed() {
    let server = TestServer::start().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::default()));
    pane.log_in();
    assert!(!contains(&pane.output, PASSWORD.as_bytes()));
    assert!(
        contains(&pane.output, USER.as_bytes()),
        "the user is echoed"
    );
    assert_eq!(server.observed().logins, 1);
    pane.type_line(b"term");
    pane.wait_for(b"xterm-256color\r\n");
}

#[test]
fn a_wrong_password_is_refused_by_the_server() {
    let server = TestServer::start().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::default()));
    pane.wait_for(b"login: ");
    pane.type_line(USER.as_bytes());
    pane.wait_for(b"Password: ");
    pane.type_line(b"wrong");
    pane.wait_for(b"Login incorrect");
    assert_eq!(server.observed().logins, 0);
}

#[test]
fn byte_255_round_trips_in_both_directions() {
    let server = TestServer::start_without_login().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::default()));
    pane.wait_for(PROMPT.as_bytes());
    pane.session.write(&[b'x', IAC, b'y', b'\r']).unwrap();
    pane.wait_for(&[
        b'y', b'o', b'u', b' ', b't', b'y', b'p', b'e', b'd', b':', b' ', b'x', IAC, b'y',
    ]);
    assert!(contains(&server.observed().received, &[b'x', IAC, b'y']));
    pane.type_line(b"bytes");
    pane.wait_for(&[b'<', IAC, 0, IAC, b'>']);
}

fn count(options: &[u8], option: u8) -> usize {
    options.iter().filter(|&&o| o == option).count()
}

#[test]
fn binary_is_asked_for_and_cr_lf_payloads_pass_intact_where_the_server_does_not_offer_it() {
    let server = TestServer::start_with(false, BinaryMode::Accept).unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::default()));
    pane.wait_for(PROMPT.as_bytes());
    assert!(
        server.wait_until(WAIT, |seen| seen.server_binary && seen.client_binary),
        "{:?}",
        server.observed()
    );
    // The server's agreement is ahead of this answer on the wire, so once the answer
    // is read the client sends and reads in BINARY.
    pane.type_line(b"term");
    pane.wait_for(b"xterm-256color\r\n");
    let seen = server.observed();
    assert_eq!(count(&seen.client_will, BINARY), 1, "{seen:?}");
    assert_eq!(count(&seen.client_do, BINARY), 1, "{seen:?}");
    assert!(seen.client_refused.is_empty(), "{seen:?}");

    // Typed: a bare CR, CR NUL, CR LF and a trailing CR, each sent as it is.
    let typed = b"a\rb\r\0c\r\nd\r";
    let before = server.observed().received.len();
    pane.session.write(typed).unwrap();
    assert!(
        server.wait_until(WAIT, |seen| seen.received.len() >= before + typed.len()),
        "{:?}",
        server.observed()
    );
    assert_eq!(&server.observed().received[before..], typed);

    // Received: the same kinds of carriage return reach the terminal unchanged.
    pane.type_line(b"crlf");
    pane.wait_for(CRLF_PAYLOAD);
}

#[test]
fn a_server_that_refuses_binary_still_logs_in_and_takes_typing() {
    let server = TestServer::start_with(true, BinaryMode::Refuse).unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::new(90, 20)));
    pane.log_in();
    pane.type_line(b"term");
    pane.wait_for(b"xterm-256color\r\n");
    pane.type_line(b"size");
    pane.wait_for(b"90x20\r\n");
    let seen = server.observed();
    assert!(!seen.server_binary && !seen.client_binary, "{seen:?}");
    // Asked once each way; the refusals are not answered, so nothing loops.
    assert_eq!(count(&seen.client_will, BINARY), 1, "{seen:?}");
    assert_eq!(count(&seen.client_do, BINARY), 1, "{seen:?}");
    assert!(seen.client_refused.is_empty(), "{seen:?}");
    assert_eq!(seen.logins, 1);
    // Enter keeps its NVT form, CR NUL, which the server reads as one line end.
    let mut line = USER.as_bytes().to_vec();
    line.extend_from_slice(b"\r\0");
    assert!(contains(&seen.received, &line), "{seen:?}");
    // The NUL padding after a bare CR is still taken out of what is shown.
    pane.type_line(b"crlf");
    pane.wait_for(b"<\r\r\n\r>");
}

#[test]
fn a_resize_is_reported_with_naws() {
    let server = TestServer::start_without_login().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::new(80, 24)));
    pane.wait_for(PROMPT.as_bytes());
    assert!(server.wait_until(WAIT, |seen| seen.window_size() == Some((80, 24))));
    pane.session.resize(PtySize::new(132, 50)).unwrap();
    assert!(server.wait_until(WAIT, |seen| seen.window_size() == Some((132, 50))));
    // The same size again, or only a new pixel size, is not reported.
    pane.session
        .resize(PtySize::new(132, 50).with_pixels(1320, 1000))
        .unwrap();
    assert_eq!(
        pane.session.size(),
        PtySize::new(132, 50).with_pixels(1320, 1000)
    );
    pane.type_line(b"size");
    pane.wait_for(b"132x50\r\n");
    assert_eq!(server.observed().window_sizes, vec![(80, 24), (132, 50)]);
}

#[test]
fn the_remote_end_closing_ends_the_session_as_exited() {
    let server = TestServer::start_without_login().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::default()));
    pane.wait_for(PROMPT.as_bytes());
    pane.type_line(b"exit");
    pane.wait("the session to end", |pane| pane.exited);
    assert!(contains(&pane.output, b"logout"));
    assert!(pane.lost.is_none());
    let deadline = Instant::now() + WAIT;
    while pane.session.try_write(b"x").is_ok() {
        assert!(Instant::now() < deadline, "writes still accepted");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A stream whose reads fail as if the connection was reset.
struct Reset;

impl AsyncRead for Reset {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset by peer",
        )))
    }
}

impl AsyncWrite for Reset {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn a_failing_connection_ends_the_session_as_lost() {
    let request = ConnectRequest::new("router.example", 23, PtySize::default())
        .over_stream(IoStream::new(Reset));
    let mut pane = Pane::open(request);
    pane.wait("the session to be lost", |pane| pane.lost.is_some());
    assert!(pane.connected);
    assert!(!pane.exited);
    assert!(pane.lost.as_deref().unwrap().contains("reset"));
}

#[test]
fn a_closed_port_fails_as_refused() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut pane = Pane::open(ConnectRequest::new("127.0.0.1", port, PtySize::default()));
    pane.wait("the attempt to fail", |pane| pane.failed.is_some());
    assert!(!pane.connected);
    assert_eq!(
        pane.failed,
        Some(ConnectError::Refused {
            target: format!("127.0.0.1:{port}")
        })
    );
}

#[test]
fn closing_ends_the_session_without_an_event() {
    let server = TestServer::start_without_login().unwrap();
    let mut pane = Pane::open(direct(&server, PtySize::default()));
    pane.wait_for(PROMPT.as_bytes());
    pane.session.close();
    assert!(pane.session.is_closed());
    assert!(pane.session.try_write(b"x").is_err());
    std::thread::sleep(Duration::from_millis(50));
    pane.pump();
    assert!(!pane.exited && pane.lost.is_none() && pane.failed.is_none());
}

#[test]
fn a_session_through_a_socks5_proxy_logs_in() {
    let server = TestServer::start().unwrap();
    let proxy = TestSocksProxy::start().unwrap();
    let config =
        ProxyConfig::new(ProxyKind::Socks5, proxy.host(), u32::from(proxy.port())).unwrap();
    let request = ConnectRequest::new("localhost", server.port(), PtySize::default())
        .with_proxy(config, None);
    let mut pane = Pane::open(request);
    pane.log_in();
    // The proxy got the name, not an address: the proxy's network resolves it.
    assert_eq!(
        proxy.requests(),
        vec![format!("localhost:{}", server.port())]
    );
    assert_eq!(server.observed().logins, 1);
}

#[test]
fn a_wrong_proxy_password_fails_at_the_proxy_without_the_password() {
    const PROXY_PASSWORD: &str = "pr0xy-hunter2";
    let server = TestServer::start_without_login().unwrap();
    let proxy = TestSocksProxy::start_with_password("alice", PROXY_PASSWORD).unwrap();
    let mut config =
        ProxyConfig::new(ProxyKind::Socks5, proxy.host(), u32::from(proxy.port())).unwrap();
    config.set_user(Some("alice")).unwrap();

    let wrong = ConnectRequest::new(server.host(), server.port(), PtySize::default())
        .with_proxy(config.clone(), Some(SecretString::new("not-it")));
    let mut pane = Pane::open(wrong);
    pane.wait("the attempt to fail", |pane| pane.failed.is_some());
    let failure = pane.failed.clone().unwrap();
    assert_eq!(failure.proxy_stage(), Some(&ProxyStage::Auth));
    assert!(!format!("{failure:?} {failure}").contains("not-it"));
    assert!(proxy.requests().is_empty());

    let right = ConnectRequest::new(server.host(), server.port(), PtySize::default())
        .with_proxy(config, Some(SecretString::new(PROXY_PASSWORD)));
    let mut pane = Pane::open(right);
    pane.wait_for(PROMPT.as_bytes());
}
