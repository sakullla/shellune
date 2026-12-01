//! Real Unix device API over a PTY; this does not simulate UART electrical signals.
#![cfg(target_os = "linux")]
use shellune_serial::{
    CloseOutcome, MAX_BAUD_RATE, SerialCause, SerialConfig, SerialEvent, SerialSession,
    SessionState,
};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::time::{Duration, Instant};

fn open_pty_pair() -> (File, File, String) {
    let (mut master, mut slave) = (-1, -1);
    let mut name = [0i8; 128];
    // SAFETY: openpty initializes both owned descriptors and a bounded PTY name.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                name.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let peer = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
        .to_str()
        .unwrap()
        .to_owned();
    (peer, slave, path)
}

#[test]
fn a_delayed_pty_peer_preserves_binary_data_and_closes_promptly() {
    let (mut peer, slave, path) = open_pty_pair();
    let mut session =
        SerialSession::open(&path, &SerialConfig::default()).expect("open real PTY slave");
    drop(slave);
    let payload: Vec<u8> = (0..=255).collect();
    session.send(&payload).expect("queue binary request");
    let expected = payload.clone();
    let worker = std::thread::spawn(move || {
        let mut request = vec![0; expected.len()];
        peer.read_exact(&mut request).unwrap();
        assert_eq!(request, expected);
        std::thread::sleep(Duration::from_secs(3));
        peer.write_all(&request).unwrap();
        peer
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut received = Vec::new();
    while received.len() < payload.len() && Instant::now() < deadline {
        for event in session.poll() {
            if let SerialEvent::Received(bytes) = event {
                received.extend(bytes);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(received, payload, "raw binary round trip through termios");
    let peer = worker.join().unwrap();
    let start = Instant::now();
    assert!(matches!(session.close(), CloseOutcome::Closed { .. }));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "idle read must be interrupted"
    );
    drop(peer);
}

#[test]
fn real_pty_opens_high_and_custom_baud_rates_and_rejects_extreme_values() {
    for baud in [14_400u32, 74_880, 250_000, 460_800, 921_600] {
        let (mut peer, slave, path) = open_pty_pair();
        let config = SerialConfig::default().with_baud(baud);
        let mut session = SerialSession::open(&path, &config)
            .unwrap_or_else(|error| panic!("opening PTY at {baud} baud failed: {error}"));
        drop(slave);

        session.send(b"ping").expect("send over custom baud PTY");
        let mut buf = [0u8; 4];
        peer.read_exact(&mut buf).expect("peer reads sent bytes");
        assert_eq!(&buf, b"ping");

        // Break is dispatched asynchronously and completes cleanly.
        session.send_break().expect("queue break on PTY");
        assert!(session.drain(Duration::from_secs(2)));

        // Unsupported modem status on a PTY returns UnsupportedConfig without closing session.
        if let Err(err) = session.modem_status() {
            assert_eq!(err.cause(), SerialCause::UnsupportedConfig);
        }
        assert_eq!(session.state(), SessionState::Open);
        assert!(matches!(session.close(), CloseOutcome::Closed { .. }));
    }

    let (_peer, _slave, path) = open_pty_pair();
    for bad_baud in [0u32, MAX_BAUD_RATE + 1] {
        let err = SerialSession::open(&path, &SerialConfig::default().with_baud(bad_baud))
            .expect_err("extreme baud must fail");
        assert_eq!(err.cause(), SerialCause::UnsupportedConfig);
    }
}
