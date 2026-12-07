//! The loopback bridge that carries a remote desktop through its proxy (R5).
//!
//! The RDP and VNC clients dial a plain TCP socket themselves and cannot speak to a
//! SOCKS5 or HTTP CONNECT proxy. A desktop connection with a proxy is therefore given
//! a listener of its own on `127.0.0.1:0`: the client is told to dial that address
//! instead of its server (the desktop crate's dial override, which keeps the server's
//! own name for the certificate check, CredSSP and everything the session reports),
//! and the bridge opens the tunnel through the proxy with
//! [`shellune_ssh::proxy::dial_via_proxy`] and copies bytes both ways.
//!
//! * The listener only binds the loopback address and carries the session's own
//!   dials and nothing more: at most as many as the protocol makes in one attempt
//!   ([`BridgeRoute::dials`]: an RDP attempt dials once, a VNC attempt dials its
//!   server again once when the session drops). Once the last dial is accepted the
//!   listener closes, so no other program on this computer can use the signed-in
//!   proxy for the rest of the session.
//! * One tunnel at a time, and the newest dial is the session's. A desktop client
//!   holds one connection; when it dials again it has given up the old one, even
//!   though that socket can stay open until the new one is in place (the desktop
//!   crate keeps a second handle to it for cancelling, replaced only once the new
//!   dial has connected). So a dial that arrives while a tunnel is open ends that
//!   tunnel and is carried itself, rather than waiting behind it or being turned away.
//! * A tunnel ends as soon as either side ends or fails: desktop protocols never
//!   half-close, and a tunnel left waiting for the other side's end would hold the
//!   session's slot for nothing.
//! * The bridge ends with its session: dropping it fires the cancel flag, which closes
//!   the listener, stops the dial in progress and the copy, and joins the worker.
//! * A proxy failure is kept as the [`ConnectError`] the proxy layer produced, which
//!   names the proxy and the stage and never the password, so the pane can say which
//!   side failed.

use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdListener};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use shellune_core::{ProxyConfig, SecretString};
use shellune_ssh::ConnectError;
use shellune_ssh::proxy::{Cancel, dial_via_proxy};
use tokio::io::AsyncWriteExt as _;

/// How long reaching the proxy and its answer may take, as one deadline.
pub const PROXY_DIAL_TIMEOUT: Duration = Duration::from_secs(20);

/// How many times one attempt of a desktop protocol dials its server.
///
/// An RDP attempt dials once and never again on its own; a VNC attempt dials again
/// once when the server drops an established session (the desktop crate's two VNC
/// attempts). A reconnect the user asks for is a new link with a bridge of its own.
#[must_use]
pub fn dials_per_attempt(protocol: shellune_core::ProtocolKind) -> usize {
    match protocol {
        shellune_core::ProtocolKind::Vnc => 2,
        _ => 1,
    }
}

/// What a bridge needs to reach the real server through its proxy.
pub struct BridgeRoute {
    /// The proxy to dial.
    pub proxy: ProxyConfig,
    /// The proxy user's password, read from the vault for this session.
    pub secret: Option<SecretString>,
    /// The server the desktop connection is for, resolved by the proxy.
    pub target_host: String,
    /// The server's port.
    pub target_port: u16,
    /// The deadline of the proxy exchange.
    pub timeout: Duration,
    /// How many connections the session may make through the bridge, one after the
    /// other; the listener closes once the last one is accepted.
    pub dials: usize,
}

/// A loopback listener in front of a proxied desktop server, for one session.
pub struct ProxyBridge {
    address: SocketAddr,
    cancel: Cancel,
    failure: Arc<Mutex<Option<ConnectError>>>,
    worker: Option<JoinHandle<()>>,
}

impl ProxyBridge {
    /// Starts listening on a free loopback port and, on a worker of its own, carries
    /// the session's connections - one at a time, at most [`BridgeRoute::dials`] of
    /// them - until the bridge is closed.
    ///
    /// # Errors
    ///
    /// Returns the system's error when no loopback port could be opened or the worker
    /// could not be started; nothing is left running then.
    pub fn open(route: BridgeRoute) -> std::io::Result<Self> {
        let listener = StdListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let cancel = Cancel::new();
        let failure = Arc::new(Mutex::new(None));
        let worker = std::thread::Builder::new()
            .name("shellune-proxy-bridge".to_owned())
            .spawn({
                let cancel = cancel.clone();
                let failure = Arc::clone(&failure);
                move || runtime.block_on(serve(listener, route, cancel, failure))
            })?;
        Ok(Self {
            address,
            cancel,
            failure,
            worker: Some(worker),
        })
    }

    /// The loopback address the desktop client dials instead of its server.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Why the proxy could not carry the connection, once it is known.
    #[must_use]
    pub fn failure(&self) -> Option<ConnectError> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops the listener, a dial in progress and the copy without waiting for the
    /// worker, which [`Self::close`] (or dropping the bridge) then joins.
    pub fn cancel(&self) {
        self.cancel.fire();
    }

    /// Stops the bridge: the listener, a dial in progress and the copy all end, and
    /// the worker is joined. Calling it twice is harmless.
    pub fn close(&mut self) {
        self.cancel.fire();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ProxyBridge {
    fn drop(&mut self) {
        self.close();
    }
}

impl std::fmt::Debug for ProxyBridge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProxyBridge")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

/// Accepts the desktop client's connections, at most `route.dials` of them, and
/// carries each through a tunnel of its own, one tunnel at a time.
///
/// A dial that arrives while a tunnel is open is the session dialling again: the
/// open tunnel ends and the new dial is carried. After the last dial is accepted the
/// listener is closed.
async fn serve(
    listener: StdListener,
    route: BridgeRoute,
    cancel: Cancel,
    failure: Arc<Mutex<Option<ConnectError>>>,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    let mut left = route.dials;
    let mut listener = (left > 0).then_some(listener);
    let route = Arc::new(route);
    // A dial accepted while the previous tunnel was still open, carried next.
    let mut redial = None;
    loop {
        let local = match redial.take() {
            Some(local) => local,
            None => {
                let Some(open) = listener.as_ref() else {
                    break;
                };
                let accepted = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    accepted = open.accept() => accepted,
                };
                let Ok((local, _)) = accepted else {
                    continue;
                };
                spend_dial(&mut left, &mut listener);
                local
            }
        };
        let tunnel = carry(
            local,
            Arc::clone(&route),
            cancel.clone(),
            Arc::clone(&failure),
        );
        tokio::pin!(tunnel);
        loop {
            tokio::select! {
                biased;
                () = &mut tunnel => break,
                accepted = accept_while_open(listener.as_ref()) => {
                    if let Ok((local, _)) = accepted {
                        // The client gave up the open tunnel by dialling again;
                        // leaving this loop drops (and so ends) that tunnel.
                        spend_dial(&mut left, &mut listener);
                        redial = Some(local);
                        break;
                    }
                }
            }
        }
    }
    // The session ended or used its dials: the listener is closed, and a tunnel that
    // is still open ends on the same cancel flag.
}

/// Counts one accepted dial, closing the listener once the session has used them all
/// so nothing else may reach the proxy through it.
fn spend_dial(left: &mut usize, listener: &mut Option<tokio::net::TcpListener>) {
    *left = left.saturating_sub(1);
    if *left == 0 {
        *listener = None;
    }
}

/// The next connection to the listener while it is open; never, once it is closed.
async fn accept_while_open(
    listener: Option<&tokio::net::TcpListener>,
) -> std::io::Result<(tokio::net::TcpStream, SocketAddr)> {
    match listener {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

/// Opens one tunnel through the proxy and copies until either side ends or fails,
/// or the bridge is closed.
///
/// The side that is still open is told the other has ended (its write half is shut)
/// and then closed as well: a desktop session never half-closes, so one side's end
/// is the tunnel's end.
async fn carry(
    mut local: tokio::net::TcpStream,
    route: Arc<BridgeRoute>,
    cancel: Cancel,
    failure: Arc<Mutex<Option<ConnectError>>>,
) {
    let _ = local.set_nodelay(true);
    let dialled = dial_via_proxy(
        &route.proxy,
        route.secret.as_ref(),
        &route.target_host,
        route.target_port,
        route.timeout,
        &cancel,
    )
    .await;
    let mut remote = match dialled {
        Ok(remote) => {
            // A later attempt that got through supersedes an earlier refusal.
            *failure.lock().unwrap_or_else(PoisonError::into_inner) = None;
            remote
        }
        Err(error) => {
            // The failure is recorded before the accepted socket closes, so the pane
            // that sees its connection end reads the proxy's own reason here.
            *failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
            return;
        }
    };
    let (mut local_read, mut local_write) = local.split();
    let (mut remote_read, mut remote_write) = tokio::io::split(&mut remote);
    let upstream = async {
        let _ = tokio::io::copy(&mut local_read, &mut remote_write).await;
        let _ = remote_write.shutdown().await;
    };
    let downstream = async {
        let _ = tokio::io::copy(&mut remote_read, &mut local_write).await;
        let _ = local_write.shutdown().await;
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => {}
        () = upstream => {}
        () = downstream => {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use shellune_core::ProxyKind;

    use super::*;

    /// A target that echoes every byte back.
    fn echo_server() -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let address = listener.local_addr().expect("address");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                std::thread::spawn(move || {
                    let mut buffer = [0_u8; 1024];
                    loop {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => return,
                            Ok(read) => {
                                if stream.write_all(&buffer[..read]).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });
        address
    }

    /// A VNC-like target that greets its first connection and then drops it, and
    /// echoes every later connection.
    fn dropping_server() -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let address = listener.local_addr().expect("address");
        std::thread::spawn(move || {
            let mut incoming = listener.incoming();
            let Some(Ok(mut first)) = incoming.next() else {
                return;
            };
            let _ = first.write_all(b"RFB 003.008\n");
            drop(first);
            for stream in incoming {
                let Ok(mut stream) = stream else { return };
                std::thread::spawn(move || {
                    let mut buffer = [0_u8; 1024];
                    loop {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => return,
                            Ok(read) => {
                                if stream.write_all(&buffer[..read]).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });
        address
    }

    /// A SOCKS5 proxy without sign-in that sends every tunnel to `target`, and
    /// records the host name each request asked for.
    fn socks5_proxy(target: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let address = listener.local_addr().expect("address");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut client) = stream else { return };
                let seen = Arc::clone(&seen);
                std::thread::spawn(move || {
                    let mut head = [0_u8; 2];
                    client.read_exact(&mut head).expect("greeting");
                    let mut methods = vec![0_u8; usize::from(head[1])];
                    client.read_exact(&mut methods).expect("methods");
                    client.write_all(&[5, 0]).expect("choice");
                    let mut request = [0_u8; 4];
                    client.read_exact(&mut request).expect("request");
                    let host = match request[3] {
                        1 => {
                            let mut ip = [0_u8; 4];
                            client.read_exact(&mut ip).expect("ipv4");
                            std::net::Ipv4Addr::from(ip).to_string()
                        }
                        3 => {
                            let mut len = [0_u8; 1];
                            client.read_exact(&mut len).expect("length");
                            let mut name = vec![0_u8; usize::from(len[0])];
                            client.read_exact(&mut name).expect("name");
                            String::from_utf8(name).expect("utf-8")
                        }
                        _ => {
                            let mut ip = [0_u8; 16];
                            client.read_exact(&mut ip).expect("ipv6");
                            std::net::Ipv6Addr::from(ip).to_string()
                        }
                    };
                    let mut port = [0_u8; 2];
                    client.read_exact(&mut port).expect("port");
                    seen.lock().expect("not poisoned").push(host);
                    let upstream = TcpStream::connect(target).expect("target");
                    client
                        .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
                        .expect("reply");
                    pipe(client, upstream);
                });
            }
        });
        (address, asked)
    }

    /// Copies bytes both ways between two sockets until either side closes.
    fn pipe(a: TcpStream, b: TcpStream) {
        let (mut a_read, mut b_write) =
            (a.try_clone().expect("clone"), b.try_clone().expect("clone"));
        let forward = std::thread::spawn(move || {
            let _ = std::io::copy(&mut a_read, &mut b_write);
            let _ = b_write.shutdown(std::net::Shutdown::Write);
        });
        let (mut b_read, mut a_write) = (b, a);
        let _ = std::io::copy(&mut b_read, &mut a_write);
        let _ = a_write.shutdown(std::net::Shutdown::Write);
        let _ = forward.join();
    }

    fn route(proxy: SocketAddr, host: &str, port: u16) -> BridgeRoute {
        BridgeRoute {
            proxy: ProxyConfig::new(
                ProxyKind::Socks5,
                proxy.ip().to_string(),
                u32::from(proxy.port()),
            )
            .expect("valid proxy"),
            secret: None,
            target_host: host.to_owned(),
            target_port: port,
            timeout: Duration::from_secs(5),
            dials: 1,
        }
    }

    /// Whether `address` refuses or closes a connection without carrying it.
    fn turned_away(address: SocketAddr) -> bool {
        let Ok(mut stray) = TcpStream::connect_timeout(&address, Duration::from_secs(1)) else {
            return true;
        };
        stray
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let _ = stray.write_all(b"stray");
        let mut byte = [0_u8; 1];
        matches!(stray.read(&mut byte), Ok(0) | Err(_))
    }

    /// Opens a connection through `address`, checks that `text` echoes back and
    /// keeps the connection open, as a live desktop session does.
    fn session(address: SocketAddr, text: &[u8]) -> TcpStream {
        let mut client = TcpStream::connect(address).expect("the bridge accepts");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        client.write_all(text).expect("write");
        let mut answer = vec![0_u8; text.len()];
        client.read_exact(&mut answer).expect("echo");
        assert_eq!(answer, text);
        client
    }

    /// Sends `text` through `address` and reads the echo back.
    fn round_trip(address: SocketAddr, text: &[u8]) -> Vec<u8> {
        let mut client = TcpStream::connect(address).expect("the bridge accepts");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        client.write_all(text).expect("write");
        let mut answer = vec![0_u8; text.len()];
        client.read_exact(&mut answer).expect("echo");
        answer
    }

    #[test]
    fn the_bridge_carries_a_connection_through_the_proxy_by_the_servers_name() {
        let target = echo_server();
        let (proxy, asked) = socks5_proxy(target);
        let bridge =
            ProxyBridge::open(route(proxy, "desktop.internal", target.port())).expect("bridge");
        assert!(bridge.address().ip().is_loopback());

        assert_eq!(
            round_trip(bridge.address(), b"hello desktop"),
            b"hello desktop"
        );
        assert_eq!(
            asked.lock().expect("not poisoned").as_slice(),
            ["desktop.internal".to_owned()],
            "the proxy resolves the server's own name"
        );
        assert!(bridge.failure().is_none());
    }

    #[test]
    fn a_vnc_client_that_dials_again_while_its_old_socket_is_open_gets_the_new_tunnel() {
        // The desktop crate keeps a second handle to the abandoned socket until the
        // new dial has connected, so the old connection is still open when the
        // redial arrives: the redial is carried, the old tunnel ends, nothing after.
        let target = echo_server();
        let (proxy, asked) = socks5_proxy(target);
        let mut route = route(proxy, "desktop.internal", target.port());
        route.dials = dials_per_attempt(shellune_core::ProtocolKind::Vnc);
        let bridge = ProxyBridge::open(route).expect("bridge");
        let mut first = session(bridge.address(), b"first");
        let mut second = session(bridge.address(), b"retry");

        let mut byte = [0_u8; 1];
        assert!(
            matches!(first.read(&mut byte), Ok(0) | Err(_)),
            "the abandoned tunnel ends once the session dialled again"
        );
        assert!(
            turned_away(bridge.address()),
            "a third dial is not the session's"
        );
        second.write_all(b"still").expect("write");
        let mut answer = [0_u8; 5];
        second.read_exact(&mut answer).expect("echo");
        assert_eq!(&answer, b"still", "the redial's tunnel is untouched");
        assert_eq!(asked.lock().expect("not poisoned").len(), 2, "two tunnels");
    }

    #[test]
    fn a_vnc_session_the_server_dropped_reconnects_through_the_bridge() {
        // The server ends the first session; the client still holds that socket
        // when it dials again, exactly as the VNC reconnect does.
        let target = dropping_server();
        let (proxy, asked) = socks5_proxy(target);
        let mut route = route(proxy, "desktop.internal", target.port());
        route.dials = dials_per_attempt(shellune_core::ProtocolKind::Vnc);
        let bridge = ProxyBridge::open(route).expect("bridge");
        let mut first = TcpStream::connect(bridge.address()).expect("the bridge accepts");
        first
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let mut banner = [0_u8; 12];
        first.read_exact(&mut banner).expect("banner");
        assert_eq!(&banner, b"RFB 003.008\n");
        let mut byte = [0_u8; 1];
        assert!(
            matches!(first.read(&mut byte), Ok(0) | Err(_)),
            "the server dropped the session"
        );

        let _second = session(bridge.address(), b"again");
        assert_eq!(asked.lock().expect("not poisoned").len(), 2, "two tunnels");
        drop(first);
    }

    #[test]
    fn a_connection_beside_the_open_rdp_tunnel_is_turned_away() {
        // Another program on this computer cannot ride the signed-in proxy while the
        // session's own tunnel is open.
        let target = echo_server();
        let (proxy, asked) = socks5_proxy(target);
        let mut route = route(proxy, "desktop.internal", target.port());
        route.dials = dials_per_attempt(shellune_core::ProtocolKind::Rdp);
        let bridge = ProxyBridge::open(route).expect("bridge");
        let mut session = session(bridge.address(), b"live");

        assert!(turned_away(bridge.address()), "the stray is not carried");
        // The session's tunnel is untouched.
        session.write_all(b"still").expect("write");
        let mut answer = [0_u8; 5];
        session.read_exact(&mut answer).expect("echo");
        assert_eq!(&answer, b"still");
        assert_eq!(asked.lock().expect("not poisoned").len(), 1, "one tunnel");
    }

    #[test]
    fn an_rdp_bridge_closes_its_listener_once_the_session_dialled() {
        let target = echo_server();
        let (proxy, _) = socks5_proxy(target);
        let mut route = route(proxy, "desktop.internal", target.port());
        route.dials = dials_per_attempt(shellune_core::ProtocolKind::Rdp);
        let bridge = ProxyBridge::open(route).expect("bridge");
        let address = bridge.address();
        let mut session = TcpStream::connect(address).expect("the bridge accepts");
        session
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        session.write_all(b"x").expect("write");
        let mut byte = [0_u8; 1];
        session.read_exact(&mut byte).expect("echo");
        let started = Instant::now();
        while TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the listener is still open after the only dial"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_proxy_that_cannot_be_reached_closes_the_connection_and_names_the_proxy_stage() {
        // A port that was free a moment ago: nothing listens there.
        let dead = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("bind")
            .local_addr()
            .expect("address");
        let bridge = ProxyBridge::open(route(dead, "desktop.internal", 3389)).expect("bridge");
        let mut client = TcpStream::connect(bridge.address()).expect("the bridge accepts");
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut byte = [0_u8; 1];
        assert!(matches!(client.read(&mut byte), Ok(0) | Err(_)));
        let started = Instant::now();
        let failure = loop {
            if let Some(failure) = bridge.failure() {
                break failure;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "no failure");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            matches!(
                failure.proxy_stage(),
                Some(shellune_ssh::ProxyStage::Connect { .. })
            ),
            "{failure:?}"
        );
    }

    #[test]
    fn closing_the_bridge_stops_its_listener() {
        let target = echo_server();
        let (proxy, _) = socks5_proxy(target);
        let mut bridge =
            ProxyBridge::open(route(proxy, "desktop.internal", target.port())).expect("bridge");
        let address = bridge.address();
        // A tunnel still open when the session ends is closed with it.
        let mut open = TcpStream::connect(address).expect("the bridge accepts");
        open.set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        open.write_all(b"x").expect("write");
        let mut byte = [0_u8; 1];
        open.read_exact(&mut byte).expect("echo");
        let started = Instant::now();
        bridge.close();
        assert!(started.elapsed() < Duration::from_secs(5), "close returns");
        assert!(
            matches!(open.read(&mut byte), Ok(0) | Err(_)),
            "the open tunnel ended with the session"
        );
        assert!(
            TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err(),
            "nothing listens after the session ended"
        );
    }

    #[test]
    fn the_proxy_password_is_not_in_the_bridge_failure() {
        let dead = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("bind")
            .local_addr()
            .expect("address");
        let mut route = route(dead, "desktop.internal", 3389);
        route.proxy = route
            .proxy
            .with_sign_in("alice", Some(shellune_core::CredentialId::new()))
            .expect("valid user");
        route.secret = Some(SecretString::new("hunter2-proxy"));
        let bridge = ProxyBridge::open(route).expect("bridge");
        let mut client = TcpStream::connect(bridge.address()).expect("the bridge accepts");
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut byte = [0_u8; 1];
        let _ = client.read(&mut byte);
        let started = Instant::now();
        let failure = loop {
            if let Some(failure) = bridge.failure() {
                break failure;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "no failure");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(!failure.to_string().contains("hunter2-proxy"));
        assert!(!format!("{failure:?}").contains("hunter2-proxy"));
    }
}
