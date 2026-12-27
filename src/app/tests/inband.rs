//! File transfers inside a terminal stream.

use super::*;

/// What lrzsz writes when it gives up: ten CANs and ten backspaces.
const LRZSZ_CANIT: &[u8] =
    b"\x18\x18\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08\x08\x08";

/// The remote shell's prompt once `sz` or `rz` exited.
const SHELL_PROMPT: &[u8] = b"\r\nuser@host:~$ ";

/// The line between a pane and the remote program the protocol crate plays: what the
/// pane wrote reaches the program, what the program writes reaches the pane as a
/// session's output does, and the program's shell prints a prompt once it exits.
struct InbandWire {
    peer: crate::app::inband::peer::Peer,
    /// Bytes of the pane's writes already handed to the program.
    heard: usize,
    /// At most this many bytes of the program's output reach the pane; the rest wait.
    limit: Option<usize>,
    delivered: usize,
    waiting: Vec<u8>,
    prompted: bool,
}

impl InbandWire {
    fn new(peer: crate::app::inband::peer::Peer) -> Self {
        Self {
            peer,
            heard: 0,
            limit: None,
            delivered: 0,
            waiting: Vec::new(),
            prompted: false,
        }
    }

    /// Delivers `bytes` and everything that follows until the line is quiet or the
    /// limit is reached.
    fn run(&mut self, cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, bytes: &[u8]) {
        self.waiting.extend_from_slice(bytes);
        for _ in 0..100_000 {
            let room = self
                .limit
                .map_or(usize::MAX, |limit| limit.saturating_sub(self.delivered));
            let take = room.min(self.waiting.len());
            if take > 0 {
                let chunk: Vec<u8> = self.waiting.drain(..take).collect();
                self.delivered += chunk.len();
                cx.update(|_window, app| {
                    pane.update(app, |pane, cx| pane.feed_live_for_test(&chunk, cx));
                });
                cx.run_until_parked();
            }
            let written = cx.update(|_window, app| pane.read(app).sent()[self.heard..].to_vec());
            self.heard += written.len();
            if written.is_empty() && (take == 0 || self.waiting.is_empty()) {
                return;
            }
            let mut back = self.peer.receive(&written);
            if self.peer.stopping() {
                let now = std::time::Instant::now();
                back.extend(self.peer.tick(now));
                back.extend(self.peer.tick(now + std::time::Duration::from_secs(1)));
            }
            if !self.prompted && !self.peer.running() && self.peer.outcome.is_some() {
                self.prompted = true;
                if !matches!(
                    self.peer.outcome,
                    Some(shellune_inband::Outcome::Completed { .. })
                ) {
                    back.extend_from_slice(LRZSZ_CANIT);
                }
                back.extend_from_slice(SHELL_PROMPT);
            }
            self.waiting.extend(back);
        }
        panic!("the transfer does not settle");
    }

    /// Whether the program heard ZMODEM's cancel sequence.
    fn heard_cancel(&self) -> bool {
        self.peer
            .heard
            .windows(shellune_inband::ZMODEM_CANCEL.len())
            .any(|window| window == shellune_inband::ZMODEM_CANCEL)
    }
}

/// A window with one local terminal that has no process: what it writes is recorded
/// and output is fed to it the way a session's is. Downloads are offered `downloads`.
fn inband_window(
    cx: &mut TestAppContext,
) -> (
    Entity<ShelluneView>,
    &mut VisualTestContext,
    SessionId,
    Entity<TerminalPane>,
    crate::app::file_prompt::ScriptedPrompts,
    PathBuf,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let prompts = cx.update(|_window, app| crate::app::file_prompt::ScriptedPrompts::install(app));
    let downloads = crate::app::view::scratch_run_root()
        .join(format!("inband-downloads-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&downloads).expect("the downloads folder can be made");
    crate::app::view::remove_with_this_test(downloads.clone());
    let id = cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.remember_download_dir_for_test(&downloads);
            view.attach_local_session_for_test(b"", Some(window), cx)
        })
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("a terminal");
    (view, cx, id, pane, prompts, downloads)
}

fn inband_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("notes.txt", b"alpha\r\nbeta\n".to_vec()),
        ("empty.txt", Vec::new()),
        ("large.bin", crate::app::inband::peer::content(180_001, 9)),
    ]
}

fn inband_status(
    cx: &mut VisualTestContext,
    pane: &Entity<TerminalPane>,
) -> crate::app::terminal::inband::InbandStatus {
    cx.update(|_window, app| pane.read(app).inband_status())
}

/// A remote `sz` sends three files: the pane offers the remembered folder, Enter takes
/// it, every file arrives intact, the transfer list follows each one with its progress
/// and its speed, and only the shell's own text reaches the terminal (R8).
#[gpui::test]
async fn a_remote_sz_saves_every_file_and_the_list_shows_progress_and_speed(
    cx: &mut TestAppContext,
) {
    let (view, cx, id, pane, prompts, downloads) = inband_window(cx);
    let mut wire = InbandWire::new(crate::app::inband::peer::Peer::sending(&inband_files()));
    wire.run(cx, &pane, &crate::app::inband::peer::Peer::sz_start());
    let status = inband_status(cx, &pane);
    assert!(status.active, "the transfer owns the terminal");
    assert_eq!(
        status.question,
        Some(crate::app::inband::Question::SaveLocation)
    );
    assert_eq!(status.offered.as_deref(), Some(downloads.as_path()));
    assert!(cx.debug_bounds("terminal.inband.save").is_some());
    assert!(
        prompts.pending().is_empty(),
        "no dialog before it is asked for"
    );

    // The line carries part of the big file first, so the list is seen mid-way.
    wire.limit = Some(wire.delivered + 60_000);
    cx.simulate_keystrokes("enter");
    wire.run(cx, &pane, &[]);
    // The line above the grid says what runs and leaves the grid its room.
    redraw(cx);
    let strip = bounds_of(cx, "terminal.inband");
    let grid = bounds_of(cx, "terminal.viewport");
    assert!(strip.size.height < px(80.0), "{strip:?}");
    assert!(grid.size.height > px(300.0), "{grid:?}");
    assert!(cx.debug_bounds("terminal.inband.cancel").is_some());
    let started = std::time::Instant::now();
    let running = cx.update(|_window, app| {
        view.update(app, |view, _cx| {
            view.transfers_mut_for_test().sample_at_for_test(started);
            view.transfer_tasks()
        })
    });
    let big = running
        .iter()
        .find(|task| task.source() == "large.bin")
        .expect("the big file is listed")
        .id();
    wire.limit = Some(wire.delivered + 60_000);
    wire.run(cx, &pane, &[]);
    cx.update(|_window, app| {
        view.update(app, |view, _cx| {
            view.transfers_mut_for_test()
                .sample_at_for_test(started + std::time::Duration::from_secs(1));
        })
    });
    let detail = cx
        .update(|_window, app| view.read(app).transfer_detail_for_test(big))
        .expect("the row is drawn");
    assert!(detail.contains('%'), "progress: {detail}");
    assert!(detail.contains("/s"), "speed: {detail}");

    wire.limit = None;
    wire.run(cx, &pane, &[]);
    for (name, content) in inband_files() {
        assert_eq!(
            std::fs::read(downloads.join(name)).expect("saved"),
            content,
            "{name}"
        );
    }
    let tasks = cx.update(|_window, app| view.read(app).transfer_tasks());
    assert_eq!(tasks.len(), 3);
    assert!(tasks.iter().all(|task| {
        task.state().is_success()
            && task.session() == id
            && task.protocol() == shellune_core::TransferProtocol::Zmodem
    }));
    assert!(!inband_status(cx, &pane).active);
    let text = screen(cx, &pane);
    assert!(
        text.contains("sz *") && text.contains("user@host:~$"),
        "{text}"
    );
    assert!(!text.contains("B0"), "no protocol byte is drawn: {text}");
    // The terminal takes typing again.
    cx.simulate_input("ls");
    assert!(
        cx.update(|_window, app| pane.read(app).sent().ends_with(b"ls")),
        "typing reaches the shell after the transfer"
    );
}

/// Escape stops a download half way: the remote end hears the cancel, the half file
/// is removed, the list says cancelled, nothing of the protocol is drawn and the
/// terminal takes typing at once (R8).
#[gpui::test]
async fn escape_stops_a_transfer_and_gives_the_terminal_back(cx: &mut TestAppContext) {
    let (view, cx, _id, pane, _prompts, downloads) = inband_window(cx);
    let mut wire = InbandWire::new(crate::app::inband::peer::Peer::sending(&inband_files()));
    wire.run(cx, &pane, &crate::app::inband::peer::Peer::sz_start());
    wire.limit = Some(wire.delivered + 50_000);
    cx.simulate_keystrokes("enter");
    wire.run(cx, &pane, &[]);
    assert!(inband_status(cx, &pane).active);
    cx.simulate_keystrokes("escape");
    assert!(
        cx.update(|_window, app| pane
            .read(app)
            .sent()
            .ends_with(shellune_inband::ZMODEM_CANCEL)),
        "the cancel went out"
    );
    wire.limit = None;
    wire.run(cx, &pane, &[]);
    assert!(wire.heard_cancel());
    assert!(!inband_status(cx, &pane).active, "the terminal is free");
    let tasks = cx.update(|_window, app| view.read(app).transfer_tasks());
    let big = tasks
        .iter()
        .find(|task| task.source() == "large.bin")
        .expect("listed");
    assert!(
        matches!(big.state(), shellune_core::TransferState::Cancelled { .. }),
        "{:?}",
        big.state()
    );
    assert!(!downloads.join("large.bin").exists());
    let partial = std::fs::read_dir(&downloads)
        .unwrap()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".shellune-part-")
        });
    assert!(!partial, "no half file is left");
    let text = screen(cx, &pane);
    assert!(text.contains("user@host:~$"), "{text}");
    assert!(!text.contains("B0") && !text.contains('\u{18}'), "{text}");
    cx.simulate_input("pwd");
    assert!(cx.update(|_window, app| pane.read(app).sent().ends_with(b"pwd")));
}
