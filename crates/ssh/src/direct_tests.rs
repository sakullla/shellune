//! A `direct-tcpip` channel opened as a byte stream (R6).
//!
//! The SSH server is the in-process jump host and the far end is a TCP service in a
//! thread of the test, so every case runs on every machine: bytes both ways, the far
//! end closing, the connection ending under the stream - closed by its owner or cut by
//! the network - and a target that refuses.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use shellune_core::{AuthMethod, HostConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::chain::{ChainEvent, ChainRequest, ChainSession, HopAuth};
use crate::forwarding::ForwardFailure;
use crate::jumpserver::JumpServer;
use crate::session::{ConnectRequest, PtySize, RemoteEvent, RemoteSession};
use crate::transport::IoStream;
use crate::{ChainFailure, DirectTcpOpening};

/// A runtime the test reads and writes the stream on. The stream does not belong to
/// it: the channel is pumped on the connection's own runtime.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// A TCP service that writes back what it reads, one client at a time.
fn echo_service() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind echo");
    let port = listener.local_addr().expect("echo address").port();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(mut client) = client else { return };
            std::thread::spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match client.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(count) => {
                            if client.write_all(&buf[..count]).is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    port
}

/// A TCP service that says `words` to each client and hangs up.
fn closing_service(words: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind service");
    let port = listener.local_addr().expect("service address").port();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(mut client) = client else { return };
            let _ = client.write_all(words);
            let _ = client.shutdown(std::net::Shutdown::Both);
        }
    });
    port
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    port
}

/// A chain without a shell to the jump host, connected.
fn connected_chain(server: &JumpServer) -> ChainSession {
    let host = HostConfig::new("jump", server.host(), server.port(), "ops").expect("host");
    let request = ChainRequest::new(
        vec![host.clone()],
        host.id(),
        vec![HopAuth::new(
            host.id(),
            AuthMethod::password("any"),
            server.known(),
        )],
        PtySize::default(),
    )
    .without_shell();
    let mut chain = ChainSession::connect(request);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        for event in chain.drain() {
            match event {
                ChainEvent::Connected { .. } => return chain,
                ChainEvent::Failed(failure) => panic!("the chain failed: {failure}"),
                _ => {}
            }
        }
        assert!(Instant::now() < deadline, "the chain never connected");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Polls an opening the way a window does, until the server answers.
fn answer(mut opening: DirectTcpOpening) -> Result<IoStream, ForwardFailure> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(answer) = opening.try_take() {
            assert!(
                matches!(opening.try_take(), Some(Err(ForwardFailure::CarrierLost))),
                "the answer is handed out once"
            );
            return answer;
        }
        assert!(Instant::now() < deadline, "the server never answered");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Reads until the stream ends or fails; `None` when it did neither in `limit`.
fn read_to_end_within(
    runtime: &tokio::runtime::Runtime,
    stream: &mut IoStream,
    limit: Duration,
) -> Option<Vec<u8>> {
    runtime.block_on(async {
        let mut read = Vec::new();
        let finished = tokio::time::timeout(limit, async {
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(count) => read.extend_from_slice(&buf[..count]),
                }
            }
        })
        .await;
        finished.ok().map(|()| read)
    })
}

#[test]
fn a_direct_stream_carries_bytes_both_ways_without_a_listener() {
    let mut server = JumpServer::start().expect("the jump host starts");
    let echo = echo_service();
    let mut chain = connected_chain(&server);
    let mut stream = answer(
        chain
            .open_direct_tcpip("127.0.0.1", echo)
            .expect("the chain is open"),
    )
    .expect("the channel opens");
    assert_eq!(
        server.direct_tcpip_requests(),
        vec![format!("127.0.0.1:{echo}")],
        "the target was asked for exactly once"
    );
    // The forwarding side of the connection was never asked for anything: the stream
    // is not a forward on this computer.
    assert!(
        chain.take_forward_link().is_some(),
        "no forward rule was involved"
    );

    let runtime = runtime();
    // More than the pipe holds, so the pump has to wait for the reader.
    let payload: Vec<u8> = (0..600 * 1024).map(|index| (index % 251) as u8).collect();
    let echoed = runtime.block_on(async {
        let (mut reader, mut writer) = tokio::io::split(&mut stream);
        let expected = payload.len();
        let write = async {
            writer.write_all(&payload).await.expect("written");
            writer.flush().await.expect("flushed");
        };
        let read = async {
            let mut echoed = Vec::with_capacity(expected);
            let mut buf = [0u8; 16 * 1024];
            while echoed.len() < expected {
                let count = reader.read(&mut buf).await.expect("read");
                assert_ne!(count, 0, "the stream ended early");
                echoed.extend_from_slice(&buf[..count]);
            }
            echoed
        };
        let ((), echoed) =
            tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(write, read) })
                .await
                .expect("the round trip finishes");
        echoed
    });
    assert!(echoed == payload, "every byte came back in order");

    chain.close();
    server.stop();
}

#[test]
fn a_direct_stream_ends_when_the_far_end_closes_it() {
    let mut server = JumpServer::start().expect("the jump host starts");
    let service = closing_service(b"bye\r\n");
    let mut chain = connected_chain(&server);
    let mut stream = answer(
        chain
            .open_direct_tcpip("127.0.0.1", service)
            .expect("the chain is open"),
    )
    .expect("the channel opens");
    let runtime = runtime();
    let read = read_to_end_within(&runtime, &mut stream, Duration::from_secs(15))
        .expect("the stream ends when the far end hangs up");
    assert_eq!(read, b"bye\r\n", "what was said arrives before the end");
    chain.close();
    server.stop();
}

#[test]
fn a_direct_stream_ends_when_its_connection_is_closed_or_cut() {
    let mut server = JumpServer::start().expect("the jump host starts");
    let echo = echo_service();
    let runtime = runtime();

    // The owner closes the chain: the stream ends with it.
    let mut chain = connected_chain(&server);
    let mut stream = answer(
        chain
            .open_direct_tcpip("127.0.0.1", echo)
            .expect("the chain is open"),
    )
    .expect("the channel opens");
    runtime.block_on(async {
        stream.write_all(b"ping").await.expect("written");
        let mut buf = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut buf))
            .await
            .expect("echoed in time")
            .expect("echoed");
        assert_eq!(&buf, b"ping");
    });
    chain.close();
    assert!(
        read_to_end_within(&runtime, &mut stream, Duration::from_secs(15)).is_some(),
        "a closed chain ends its stream"
    );
    assert!(
        matches!(
            chain.open_direct_tcpip("127.0.0.1", echo),
            Err(ForwardFailure::CarrierLost)
        ),
        "a closed chain opens nothing"
    );

    // The network cuts the connection: the stream ends too.
    let mut chain = connected_chain(&server);
    let mut stream = answer(
        chain
            .open_direct_tcpip("127.0.0.1", echo)
            .expect("the chain is open"),
    )
    .expect("the channel opens");
    server.drop_connections();
    assert!(
        read_to_end_within(&runtime, &mut stream, Duration::from_secs(30)).is_some(),
        "a cut connection ends its stream"
    );
    let failed = {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let events = chain.drain();
            if events
                .iter()
                .any(|event| matches!(event, ChainEvent::Failed(_)))
            {
                break true;
            }
            if Instant::now() > deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    assert!(failed, "the chain reports the cut as well");
    chain.close();
    server.stop();
}

#[test]
fn a_refused_target_is_named_and_nothing_is_streamed() {
    let mut server = JumpServer::start().expect("the jump host starts");
    let mut chain = connected_chain(&server);
    let port = closed_port();
    let opening = chain
        .open_direct_tcpip("127.0.0.1", port)
        .expect("the chain is open");
    assert_eq!(opening.target(), format!("127.0.0.1:{port}"));
    match answer(opening) {
        Err(ForwardFailure::TargetUnreachable {
            host,
            port: refused,
            ..
        }) => {
            assert_eq!(host, "127.0.0.1");
            assert_eq!(refused, port);
        }
        Err(other) => panic!("the refusal names the target, got {other:?}"),
        Ok(_) => panic!("nothing listens on {port}"),
    }
    // The connection is still usable after a refused channel.
    let echo = echo_service();
    assert!(
        answer(
            chain
                .open_direct_tcpip("127.0.0.1", echo)
                .expect("the chain is open")
        )
        .is_ok()
    );
    chain.close();
    server.stop();
}

/// A direct session's shared transport opens the same kind of stream, and waiting
/// for the answer works as well as polling for it.
#[test]
fn a_shared_transport_opens_a_direct_stream_too() {
    let mut server = JumpServer::start().expect("the jump host starts");
    let echo = echo_service();
    let request = ConnectRequest::new(
        server.host(),
        server.port(),
        "ops",
        AuthMethod::password("any"),
        PtySize::default(),
        server.known(),
    )
    .without_shell();
    let mut session = RemoteSession::connect(request);
    let deadline = Instant::now() + Duration::from_secs(15);
    'connected: loop {
        for event in session.drain() {
            match event {
                RemoteEvent::Connected => break 'connected,
                RemoteEvent::Failed(error) => panic!("the session failed: {error}"),
                _ => {}
            }
        }
        assert!(Instant::now() < deadline, "the session never connected");
        std::thread::sleep(Duration::from_millis(10));
    }
    let transport = session.shared_transport().expect("a live transport");
    let opening = transport
        .open_direct_tcpip("127.0.0.1", echo)
        .expect("the transport is open");
    drop(transport);
    let runtime = runtime();
    let mut stream = runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(15), opening.wait()).await })
        .expect("answered in time")
        .expect("the channel opens");
    runtime.block_on(async {
        stream.write_all(b"over ssh").await.expect("written");
        let mut buf = [0u8; 8];
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut buf))
            .await
            .expect("echoed in time")
            .expect("echoed");
        assert_eq!(&buf, b"over ssh");
    });
    session.close();
    assert!(
        read_to_end_within(&runtime, &mut stream, Duration::from_secs(15)).is_some(),
        "a closed session ends its stream"
    );
    server.stop();
}

/// A stream asked for while the chain is still dialling is opened once the target is
/// in, and the chain itself reports nothing wrong.
#[test]
fn a_stream_request_before_the_chain_connects_waits_for_it() {
    let mut server = JumpServer::start().expect("the jump host starts");
    let echo = echo_service();
    let host = HostConfig::new("jump", server.host(), server.port(), "ops").expect("host");
    let request = ChainRequest::new(
        vec![host.clone()],
        host.id(),
        vec![HopAuth::new(
            host.id(),
            AuthMethod::password("any"),
            server.known(),
        )],
        PtySize::default(),
    )
    .without_shell();
    let mut chain = ChainSession::connect(request);
    // Asked at once: the target opens it when the chain is in.
    let opening = chain
        .open_direct_tcpip("127.0.0.1", echo)
        .expect("the chain is open");
    let stream = answer(opening);
    assert!(stream.is_ok(), "the request waited for the chain");
    let failures: Vec<ChainFailure> = chain
        .drain()
        .into_iter()
        .filter_map(|event| match event {
            ChainEvent::Failed(failure) => Some(failure),
            _ => None,
        })
        .collect();
    assert!(failures.is_empty(), "{failures:?}");
    chain.close();
    server.stop();
}
