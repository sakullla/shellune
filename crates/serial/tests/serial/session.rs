//! The serial backend, end to end (R17, R21).
//!
//! Two kinds of test live here, and the names say which is which:
//!
//! * the tests that call the real backend - the port list and opening a port that is not
//!   there - run against the operating system and prove the system API is reached and its
//!   answers are translated into a reason;
//! * the tests that drive [`shellune_serial::testing`] run a real [`SerialSession`] - its
//!   reader thread, writer thread, bounded queue, cancellation and close - over an
//!   in-memory port. They prove this crate's behaviour with bytes, bounds and a driver
//!   that stops answering. They are not evidence about a UART, a cable or a virtual
//!   com0com pair, and nothing here is written as if they were.

use std::time::{Duration, Instant};

use shellune_serial::testing::{FakeSpec, fake, session_over, session_over_with, session_pair};
use shellune_serial::{
    CloseOutcome, DataBits, FlowControl, Parity, RawCodeKind, RawError, SerialCause, SerialConfig,
    SerialError, SerialEvent, SerialSession, SessionLimits, SessionState, StopBits,
};

/// Polls a session until it has delivered `want` bytes, or the timeout runs out.
fn collect_bytes(session: &mut SerialSession, want: usize, timeout: Duration) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    let mut collected = Vec::new();
    while collected.len() < want && Instant::now() < deadline {
        for event in session.poll() {
            if let SerialEvent::Received(data) = event {
                collected.extend_from_slice(&data);
            }
        }
        if collected.len() < want {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    collected
}

/// Polls a session until a predicate holds for one of its events.
fn poll_until(
    session: &mut SerialSession,
    timeout: Duration,
    mut matches: impl FnMut(&SerialEvent) -> bool,
) -> Option<SerialEvent> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for event in session.poll() {
            if matches(&event) {
                return Some(event);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

#[test]
fn a_virtual_pair_carries_ascii_utf8_nul_and_invalid_utf8_unchanged() {
    // Non-default settings on purpose: 7E2 with hardware flow control is nothing like the
    // default, and the bytes must not depend on what the settings are.
    let config = SerialConfig::new(
        57_600,
        DataBits::Seven,
        Parity::Even,
        StopBits::Two,
        FlowControl::Hardware,
    );
    let (mut left, mut right) = session_pair(FakeSpec::new(), FakeSpec::new(), config);

    let payload = [
        b"AT+VER?\r\n".as_slice(),
        "温度 23.5\u{00b0}C\n".as_bytes(),
        &[0x00],
        &[0xff, 0xfe, 0xc3, 0x28],
    ]
    .concat();
    left.send(&payload).expect("the queue is empty");
    let received = collect_bytes(&mut right, payload.len(), Duration::from_secs(5));
    assert_eq!(received, payload, "bytes must survive the pair unchanged");

    // The other direction too, so neither end is special.
    let back = [0x00u8, 0x41, 0x80, 0x0d];
    right.send(&back).expect("the queue is empty");
    let returned = collect_bytes(&mut left, back.len(), Duration::from_secs(5));
    assert_eq!(returned, back);
}

#[test]
fn a_full_send_queue_refuses_bytes_instead_of_dropping_them() {
    // The driver never accepts a write, so the queue fills up and stays full.
    let limits = SessionLimits {
        queued_frames: 3,
        queued_bytes: 24,
        pending_rx_bytes: 4096,
        close_timeout: Duration::from_millis(500),
    };
    let port = fake("fake-a", FakeSpec::new().holding_writes());
    let mut session = session_over_with(port.clone(), SerialConfig::default(), limits);

    let frame = [b'x'; 8];
    let mut accepted = 0usize;
    let mut refusal = None;
    for _ in 0..6 {
        match session.send(&frame) {
            Ok(_) => accepted += 1,
            Err(error) => {
                refusal = Some(error);
                break;
            }
        }
    }
    let refusal = refusal.expect("the queue must reach its limit and refuse");
    assert_eq!(refusal.cause(), SerialCause::QueueFull);
    assert!(
        refusal.detail().unwrap_or_default().contains("at most 3"),
        "{refusal}"
    );
    assert!((1..6).contains(&accepted), "accepted {accepted}");

    // Everything the queue accepted is still there: nothing was thrown away to make room.
    assert_eq!(session.queued_bytes(), accepted * frame.len());
    assert!(session.pending_frames() <= accepted);
    assert!(session.pending_frames() + 1 >= accepted);
    assert!(port.written().is_empty(), "the driver accepted nothing");

    let _ = session.close();
}

#[test]
fn a_frame_the_driver_takes_in_pieces_is_reported_and_not_replayed() {
    // The driver accepts three bytes and then stops accepting: the close lands inside the
    // frame, which is the case "a partial write must not be replayed" is about.
    let limits = SessionLimits {
        queued_frames: 8,
        queued_bytes: 1024,
        pending_rx_bytes: 1024,
        close_timeout: Duration::from_millis(500),
    };
    let port = fake(
        "fake-a",
        FakeSpec::new().with_write_chunk(3).stalling_after(1),
    );
    let mut session = session_over_with(port.clone(), SerialConfig::default(), limits);

    let payload: Vec<u8> = (0..9u8).map(|byte| b'A' + byte).collect();
    let frame = session.send(&payload).expect("the queue is empty");

    let first = poll_until(&mut session, Duration::from_secs(2), |event| {
        matches!(event, SerialEvent::Sent { .. })
    });
    let Some(SerialEvent::Sent {
        frame: sent_frame,
        bytes,
    }) = first
    else {
        panic!("the driver accepted the first piece");
    };
    assert_eq!(sent_frame, frame);
    assert_eq!(bytes, 3);

    let outcome = session.close();
    assert!(
        matches!(outcome, CloseOutcome::Closed { .. }),
        "{outcome:?}"
    );

    let mut incomplete = None;
    for event in session.poll() {
        if let SerialEvent::SendIncomplete {
            frame,
            sent,
            requested,
        } = event
        {
            assert_eq!(frame, 0);
            incomplete = Some((sent, requested));
        }
    }
    let (sent, requested) = incomplete.expect("the stopped frame must be reported");
    assert_eq!((sent, requested), (3, payload.len()));

    // The port received exactly the prefix once: not the frame again from the top, and
    // never a byte twice, which is what replaying a partial write would look like.
    assert_eq!(port.written(), payload[..3].to_vec());
}

#[test]
fn a_driver_that_never_answers_keeps_the_port_in_closing() {
    // The recipe's fourth outcome: a driver that does not complete the cancelled
    // operation must not be reported as released, and the port must not be reused.
    let limits = SessionLimits {
        close_timeout: Duration::from_millis(120),
        ..SessionLimits::default()
    };
    let port = fake("fake-a", FakeSpec::new().ignoring_interrupt());
    let mut session = session_over_with(port.clone(), SerialConfig::default(), limits);
    // The read has to be in flight for this test to be about a stuck driver. A fixed
    // pause is not enough on a loaded machine: the close would then find no read to
    // cancel and rightly report the port released. Wait until the read has started.
    let started = Instant::now() + Duration::from_secs(5);
    while port.reads_started() == 0 {
        assert!(
            Instant::now() < started,
            "the reader never reached its first read"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let outcome = session.close();
    assert!(
        matches!(outcome, CloseOutcome::StillClosing { .. }),
        "a stuck driver must not be reported as released: {outcome:?}"
    );
    assert_eq!(session.state(), SessionState::Closing);
    assert!(!port.is_released(), "the port is still owned");

    port.release_driver();
    let deadline = Instant::now() + Duration::from_secs(5);
    let outcome = loop {
        let outcome = session.close();
        if !matches!(outcome, CloseOutcome::StillClosing { .. }) || Instant::now() >= deadline {
            break outcome;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(
        matches!(outcome, CloseOutcome::Closed { .. }),
        "{outcome:?}"
    );
    assert_eq!(session.state(), SessionState::Closed);
    assert!(port.is_released());
}

#[test]
fn an_unplugged_device_is_reported_as_a_disconnect_and_the_port_is_released() {
    let failure = SerialError::new(SerialCause::Disconnected)
        .at("fake-a")
        .with_raw(RawError::new(RawCodeKind::Win32, 1167));
    let port = fake("fake-a", FakeSpec::new().failing_reads(failure.clone()));
    let mut session = session_over(port.clone(), SerialConfig::default());

    let event = poll_until(&mut session, Duration::from_secs(2), |event| {
        matches!(event, SerialEvent::Disconnected { .. })
    });
    let Some(SerialEvent::Disconnected { error }) = event else {
        panic!("a failing read must be reported as a disconnect");
    };
    assert_eq!(error.cause(), SerialCause::Disconnected);
    assert_eq!(error.raw().map(RawError::code), Some(1167));

    // The session settles into its final state and lets the port go.
    let deadline = Instant::now() + Duration::from_secs(2);
    while (session.state() != SessionState::Failed || !port.is_released())
        && Instant::now() < deadline
    {
        let _ = session.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.state(), SessionState::Failed);
    assert!(port.is_released());
    assert_eq!(
        session.send(b"x").unwrap_err().cause(),
        SerialCause::Disconnected
    );
}
