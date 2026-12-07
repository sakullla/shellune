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
//! * The listener only binds the loopback address and lives exactly as long as the
//!   session: every connection the client makes meanwhile - a VNC client dials its
//!   server again once when the server closes during the handshake, through the same
//!   dial override - gets a tunnel of its own.
//! * The bridge ends with its session: dropping it fires the cancel flag, which closes
//!   the listener, stops every dial in progress and every copy, and joins the worker.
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

/// How long reaching the proxy and its answer may take, as one deadline.
pub const PROXY_DIAL_TIMEOUT: Duration = Duration::from_secs(20);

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
    /// every connection the session makes until the bridge is closed.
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

/// Accepts the desktop client's connections for as long as the session lives and
/// carries each one through its own tunnel.
async fn serve(
    listener: StdListener,
    route: BridgeRoute,
    cancel: Cancel,
    failure: Arc<Mutex<Option<ConnectError>>>,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    let route = Arc::new(route);
    loop {
        let accepted = tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((local, _)) = accepted else {
            continue;
        };
        tokio::spawn(carry(
            local,
            Arc::clone(&route),
            cancel.clone(),
            Arc::clone(&failure),
        ));
    }
    // The session ended: the listener closes here, and every tunnel still open sees
    // the same cancel flag and ends.
}

/// Opens one tunnel through the proxy and copies until either side ends or the
/// bridge is closed.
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
    tokio::select! {
        biased;
        () = cancel.cancelled() => {}
        _ = tokio::io::copy_bidirectional(&mut local, &mut remote) => {}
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
        }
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

        assert_eq!(round_trip(bridge.address(), b"hello desktop"), b"hello desktop");
        assert_eq!(
            asked.lock().expect("not poisoned").as_slice(),
            ["desktop.internal".to_owned()],
            "the proxy resolves the server's own name"
        );
        assert!(bridge.failure().is_none());
    }

    #[test]
    fn a_client_that_dials_again_during_the_session_gets_another_tunnel() {
        // A VNC client dials its server a second time, through the same override,
        // when the server closes during the handshake; both dials are carried.
        let target = echo_server();
        let (proxy, asked) = socks5_proxy(target);
        let bridge =
            ProxyBridge::open(route(proxy, "desktop.internal", target.port())).expect("bridge");
        assert_eq!(round_trip(bridge.address(), b"first"), b"first");
        assert_eq!(round_trip(bridge.address(), b"retry"), b"retry");
        // And two at once.
        let mut one = TcpStream::connect(bridge.address()).expect("one");
        let mut two = TcpStream::connect(bridge.address()).expect("two");
        for (stream, text) in [(&mut one, b"one"), (&mut two, b"two")] {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            stream.write_all(text).expect("write");
        }
        let mut answer = [0_u8; 3];
        one.read_exact(&mut answer).expect("echo one");
        assert_eq!(&answer, b"one");
        two.read_exact(&mut answer).expect("echo two");
        assert_eq!(&answer, b"two");
        assert_eq!(asked.lock().expect("not poisoned").len(), 4, "every dial tunnels");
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
