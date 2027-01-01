//! Tests that mount the real [`ShelluneView`] in a test window.
//!
//! This file holds only what several of them share: files and servers on the test's own
//! ground, windows, clicks and keys. Each test lives with its feature in a module below.

use crate::app::actions::{GoToHosts, GoToLocalShells, GoToSettings, ToggleLanguage};
use crate::app::copy::{self, Locale};
use crate::app::desktop::scripted::{ScriptedLink, solid};
use crate::app::desktop::{Buttons, DesktopInput, LinkEvent, LinkFailure, LinkState};
use crate::app::files::{FileSource, FilesStop};
use crate::app::hosts::ConnectionFormField;
use crate::app::keymap::Keymap;
use crate::app::layout::Direction;
use crate::app::nav::{Destination, Platform};
use crate::app::remote::RemoteStatus;
use crate::app::serial::SerialLink;
use crate::app::terminal::{SearchNote, SnippetOffer, SourceEvent, TerminalPane};
use crate::app::theme::{self, Motion, Tone, Zoom};
use crate::app::workspace::{Failure, SectionState, Workspace, sanitize_diagnostic};
use crate::app::{DEFAULT_WINDOW_SIZE, ShelluneView, key_bindings};
use gpui::prelude::*;
use gpui::{
    ClipboardItem, Entity, IntoElement, Modifiers, MouseButton, Pixels, Render, ScrollDelta,
    ScrollWheelEvent, Size, TestAppContext, VisualTestContext, div, point, px, size,
};
use shellune_core::{
    Capability, Endpoint, EventTag, ForwardBook, ForwardRule, GroupPath, HostConfig, HostId,
    LocalShell, PaneNode, PaneTarget, PanelConfig, PanelSection, Session, SessionFailure,
    SessionId, SessionKind, SessionState, SplitAxis, TerminalMode, WorkspaceSnapshot, WorkspaceTab,
    X11Forwarding,
};
use shellune_serial::testing::FakePort;
use shellune_storage::{
    ForwardStore, HostBook, HostEdit, HostKey, HostStore, TrustStore, WORKSPACE_FILE_NAME,
    WorkspaceStore,
};
use shellune_terminal::{BlockStatus, GridSize, TermMode, encode_paste};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn design_window() -> Size<Pixels> {
    size(px(DEFAULT_WINDOW_SIZE.0), px(DEFAULT_WINDOW_SIZE.1))
}

fn close_test_windows(cx: &mut TestAppContext) {
    for handle in cx.windows() {
        let _ = cx.update_window(handle, |_, window, _| window.remove_window());
    }
    cx.run_until_parked();
}

/// A window tall enough to show the whole settings page at once.
///
/// The shortcut rows sit below the fold of the regular window, where a user reaches
/// them by scrolling; a test that clicks them uses this instead.
fn tall_window() -> Size<Pixels> {
    size(px(DEFAULT_WINDOW_SIZE.0), px(2400.0))
}

fn assert_within_width(bounds: gpui::Bounds<Pixels>, viewport: Size<Pixels>, what: &str) {
    assert!(
        bounds.size.width > px(0.0),
        "{what} was measured with an empty box: {bounds:?}"
    );
    assert!(
        bounds.origin.x >= px(-0.5),
        "{what} starts left of the window: {bounds:?}"
    );
    assert!(
        bounds.origin.x + bounds.size.width <= viewport.width + px(0.5),
        "{what} extends past the right edge ({bounds:?} in {viewport:?})"
    );
}

fn assert_inside_bounds(inner: gpui::Bounds<Pixels>, outer: gpui::Bounds<Pixels>, what: &str) {
    assert!(
        inner.origin.x >= outer.origin.x - px(0.5)
            && inner.origin.y >= outer.origin.y - px(0.5)
            && inner.origin.x + inner.size.width <= outer.origin.x + outer.size.width + px(0.5)
            && inner.origin.y + inner.size.height <= outer.origin.y + outer.size.height + px(0.5),
        "{what} is not inside its container: {inner:?} in {outer:?}"
    );
}

fn assert_fits_inside(bounds: gpui::Bounds<Pixels>, viewport: Size<Pixels>, what: &str) {
    assert!(
        bounds.size.width > px(0.0) && bounds.size.height > px(0.0),
        "{what} was measured with an empty box: {bounds:?}"
    );
    assert!(
        bounds.origin.x >= px(-0.5) && bounds.origin.y >= px(-0.5),
        "{what} starts outside the window: {bounds:?}"
    );
    assert!(
        bounds.origin.x + bounds.size.width <= viewport.width + px(0.5),
        "{what} extends past the right edge ({bounds:?} in {viewport:?})"
    );
    assert!(
        bounds.origin.y + bounds.size.height <= viewport.height + px(0.5),
        "{what} extends past the bottom edge ({bounds:?} in {viewport:?})"
    );
}

fn bounds_of(cx: &mut VisualTestContext, selector: &str) -> gpui::Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was never rendered"))
}

/// The choices of a filter stand inside its track, and the track ends above what follows.
fn assert_choices_in_track(
    cx: &mut VisualTestContext,
    track: &str,
    prefix: &str,
    choices: &[&str],
    below: &str,
    what: &str,
) {
    let around = bounds_of(cx, track);
    for choice in choices {
        let choice = format!("{prefix}.{choice}");
        assert_inside_bounds(bounds_of(cx, &choice), around, &format!("{what}: {choice}"));
    }
    let next = bounds_of(cx, below).top();
    assert!(
        around.bottom() <= next + px(0.5),
        "{what}: {track} ends at {:?}, over {below} at {next:?}",
        around.bottom()
    );
}

/// Where the title of a full page stands: from the left of its head, and in the window
/// from the top, so that a wider sidebar does not count.
fn title_in_page(cx: &mut VisualTestContext) -> gpui::Point<Pixels> {
    redraw(cx);
    let title = bounds_of(cx, "header.title");
    point(
        title.left() - bounds_of(cx, "page.header").left(),
        title.top(),
    )
}

fn destination_of(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Destination {
    cx.update(|_window, app| view.read(app).workspace().destination())
}

/// Mounts a bare terminal pane so the input path and the grid can be driven
/// without going through the whole shell.
struct PaneHarness {
    pane: Entity<TerminalPane>,
}

impl Render for PaneHarness {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        div().size_full().child(self.pane.clone())
    }
}

fn pane_with<'a>(
    content: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<TerminalPane>, &'a mut VisualTestContext) {
    let pane = cx.new(|pane_cx| {
        TerminalPane::without_process(
            LocalShell::new("Test shell", "test-shell"),
            shellune_core::EventTag::new(shellune_core::SessionId::new(), 0),
            GridSize::new(40, 10),
            shellune_terminal::DEFAULT_FONT_SIZE,
            theme::Appearance::Dark,
            Locale::English,
            pane_cx,
        )
    });
    let harness_pane = pane.clone();
    let (_harness, cx) = cx.add_window_view(move |_window, _cx| PaneHarness { pane: harness_pane });

    if !content.is_empty() {
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| pane.feed_for_test(content.as_bytes(), cx));
        });
    }
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
    cx.run_until_parked();
    (pane, cx)
}

/// Forty lines, every tenth of which holds the word the find bar tests search for.
fn lines_with_needles() -> String {
    needle_lines(40)
}

/// `count` lines, every tenth of which holds the word the find bar tests search for.
fn needle_lines(count: usize) -> String {
    (0..count)
        .map(|line| {
            if line % 10 == 0 {
                format!("needle line {line}")
            } else {
                format!("line {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn search_state_of(
    pane: &Entity<TerminalPane>,
    cx: &mut VisualTestContext,
) -> crate::app::terminal::SearchBarState {
    cx.update(|_window, app| pane.read(app).search_state())
}

/// A directory that removes itself when the test ends.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// A new directory in this run's own folder (see `scratch_run_root`), so a later run
    /// with the same process id never reads it; it is removed when it is dropped.
    fn new(tag: &str) -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = crate::app::view::scratch_run_root().join(format!(
            "dir-{}-{tag}",
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir_all(&path).expect("the test directory can be created");
        // Dropping it removes it; what a window still held open then (a file view's
        // folder) goes when the test's thread ends, after the window.
        crate::app::view::remove_with_this_test(path.clone());
        Self { path }
    }

    fn path(&self) -> PathBuf {
        self.path.clone()
    }

    fn store(&self) -> HostStore {
        HostStore::at(&self.path)
    }

    fn file(&self) -> PathBuf {
        self.path.join("hosts.json")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Mounts the shell on the hosts destination with an explicit store.
fn hosts_view(
    cx: &mut TestAppContext,
    store: HostStore,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(Destination::Hosts);
    let (view, cx) =
        cx.add_window_view(move |_window, cx| ShelluneView::with_store(cx, workspace, store));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    (view, cx)
}

/// Dispatches a keyboard action and lets the window settle.
fn go(cx: &mut VisualTestContext, action: impl gpui::Action) {
    cx.dispatch_action(action);
    cx.run_until_parked();
}

/// Clicks the centre of a rendered element.
/// Opens the default shell the way a person does from the header: "+" opens the
/// launcher, and Enter in its search opens the default shell.
fn new_default_shell(cx: &mut VisualTestContext) {
    click(cx, "header.primary");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

/// Does what a person does before pressing a part of a host form that is not in sight:
/// opens the list of sign-in methods, unfolds Advanced, scrolls the form.
fn reach_form_control(cx: &mut VisualTestContext, selector: &str) {
    if cx.debug_bounds(selector).is_none() {
        let list = selector
            .split_once(".method.")
            .and_then(|(form, _)| match form {
                "hosts.auth.remote" => Some("hosts.auth"),
                "quick" => Some("quick.methods"),
                "remote" => Some("remote.methods"),
                _ => None,
            });
        let folded = ["editor.tab.", "field.group", "field.tags"]
            .iter()
            .any(|part| selector.contains(part));
        if let Some(list) = list {
            click(cx, list);
        } else if folded && selector.starts_with("hosts.") {
            click(cx, "hosts.editor.advanced");
        } else if folded && selector.starts_with("connection.") {
            click(cx, "connection.editor.advanced");
        }
        return;
    }
    let in_form = !selector.contains(".method.")
        && [
            "hosts.auth",
            "hosts.field.",
            "hosts.key.",
            "hosts.remember",
            "hosts.editor.advanced",
            "hosts.editor.tab.",
            "connection.field.",
            "connection.auth.",
            "connection.editor.advanced",
        ]
        .iter()
        .any(|part| selector.starts_with(part));
    if in_form && let Some(form) = cx.debug_bounds("hosts.editor.body") {
        let row = bounds_of(cx, selector);
        let shift = if row.top() < form.top() {
            form.top() - row.top()
        } else {
            (form.bottom() - row.bottom()).min(px(0.0))
        };
        if shift != px(0.0) {
            cx.simulate_mouse_move(form.center(), None, Modifiers::default());
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: form.center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.0), shift)),
                ..Default::default()
            });
            cx.run_until_parked();
        }
    }
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    reach_form_control(cx, selector);
    let bounds = bounds_of(cx, selector);
    let center = bounds.center();
    cx.simulate_click(point(center.x, center.y), Modifiers::default());
    cx.run_until_parked();
}

/// Opens the menu behind `opener` and takes its choice `item`.
fn pick(cx: &mut VisualTestContext, opener: &str, item: &str) {
    click(cx, opener);
    click(cx, item);
}

fn right_click(cx: &mut VisualTestContext, selector: &str) {
    let bounds = bounds_of(cx, selector);
    let center = bounds.center();
    cx.simulate_mouse_down(
        point(center.x, center.y),
        MouseButton::Right,
        Modifiers::default(),
    );
    cx.simulate_mouse_up(
        point(center.x, center.y),
        MouseButton::Right,
        Modifiers::default(),
    );
    cx.run_until_parked();
}

/// Moves the pointer onto the centre of a rendered element, the way a person does
/// before clicking it.
fn hover(cx: &mut VisualTestContext, selector: &'static str) {
    let center = bounds_of(cx, selector).center();
    cx.simulate_mouse_move(point(center.x, center.y), None, Modifiers::default());
    cx.run_until_parked();
}

/// Clicks a form field and types into it, the way a user does.
fn type_into(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    click(cx, selector);
    cx.simulate_input(text);
    cx.run_until_parked();
}

/// Unfolds the file view's filter and types into it.
fn filter_files(cx: &mut VisualTestContext, text: &str) {
    click(cx, "files.filter.toggle");
    cx.simulate_input(text);
    cx.run_until_parked();
}

/// Empties a field from its end.
///
/// The click that focuses the field also places the caret where it lands, which is
/// inside a text as wide as half the field; the caret is taken to the end first, so
/// every backspace removes a character.
fn clear_field(cx: &mut VisualTestContext, selector: &'static str, characters: usize) {
    click(cx, selector);
    cx.simulate_keystrokes("end");
    for _ in 0..characters {
        cx.simulate_keystrokes("backspace");
    }
    cx.run_until_parked();
}

fn stored_host(
    name: &str,
    address: &str,
    port: u16,
    user: &str,
    group: Option<&str>,
) -> HostConfig {
    let mut host = HostConfig::new(name, address, port, user).expect("a valid test host");
    host.set_group(group);
    host
}

/// Writes a book with the given hosts, as a previous run would have left it.
fn seed(store: &HostStore, hosts: Vec<HostConfig>) -> HostBook {
    // A fresh book, not a load: some tests seed over a file that is deliberately
    // damaged, and the point of the seed is what the next run must read.
    let mut book = HostBook::new();
    for host in hosts {
        book.apply(&HostEdit::create(host))
            .expect("the host is inserted");
    }
    store.save(&book).expect("the book saves");
    book
}

/// A window on the settings page, with the stores in a scratch directory.
fn settings_view<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(Destination::Settings);
    let (view, cx) =
        cx.add_window_view(move |_window, cx| ShelluneView::with_store(cx, workspace, dir.store()));
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    (view, cx)
}

/// Mounts the shell on the hosts destination with its own host store and trust
/// file, so a test never reads or writes the developer's records.
fn hosts_view_with_trust<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(Destination::Hosts);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    (view, cx)
}

/// A presented identity a test can ask about.
fn presented_key(byte: u8) -> shellune_ssh::PresentedKey {
    shellune_ssh::PresentedKey {
        algorithm: "ssh-ed25519".to_owned(),
        fingerprint: shellune_core::sha256_fingerprint(&[byte; 32]).expect("a digest"),
        public_key: "AAAAC3NzaC1lZDI1NTE5AAAAIK6Lk1FqcnKXBppTRsW38vMVUrRnrLv6rQbxs6aDboAs"
            .to_owned(),
    }
}

/// Sends text to a pane through the same entry the input method commits through.
///
/// The pane is mounted inside the shell view here, so a test cannot rely on the
/// window's focus being on the terminal: this calls the commit path directly, which
/// is what an input method does once it hands over the characters.
fn type_into_pane(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, text: &str) {
    use gpui::EntityInputHandler;

    cx.update(|window, app| {
        pane.update(app, |pane, cx| {
            pane.replace_text_in_range(None, text, window, cx);
        });
    });
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.pump_once(cx);
        });
    });
}

/// The state of one session, or None when the shell does not list it.
fn session_state(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> Option<SessionState> {
    cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .session(id)
            .map(|session| session.state().clone())
    })
}

/// One remote tab that connected through the form, before anything went wrong.
///
/// `extra` hosts are saved beside it and remember nothing, so opening one leaves its
/// form waiting. The returned closure remembers the password of the connected host;
/// from then on every dial of it is the real one-click dial.
fn connected_remote_tab<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    x11: X11Forwarding,
    extra: Vec<HostConfig>,
) -> (
    Entity<ShelluneView>,
    &'a mut VisualTestContext,
    SessionId,
    impl FnOnce(),
) {
    let mut host = stored_host("mirror", "127.0.0.1", 1, "deploy", None);
    host.set_auth(Some(shellune_core::AuthMethodKind::Password));
    host.set_remember_secret(true);
    host.set_x11(x11);
    let host_id = host.id();
    let mut hosts = vec![host];
    hosts.extend(extra);
    seed(&dir.store(), hosts);
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let shared: Arc<dyn shellune_storage::SecretStore> = secrets.clone();
    let mut workspace = Workspace::new();
    workspace.select(Destination::Hosts);
    let store = dir.store();
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_secrets_for_test(cx, workspace, store, shared)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    click(cx, "hosts.row.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).remote_state().map(|panel| panel.host().id())),
        Some(host_id),
        "the first row is the host this tab connects to"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        0,
        "nothing is remembered yet, so the form waits instead of dialling"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"first process\r\n$ ".to_vec()),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.pump_remote_once(cx);
        });
    });
    cx.run_until_parked();
    let id = cx
        .update(|_window, app| view.read(app).active_session())
        .expect("the connected session is on screen");
    assert_eq!(session_state(cx, &view, id), Some(SessionState::Connected));
    let remember = move || {
        // An entry an older build saved: the reconnect migrates it (R3).
        secrets.seed_legacy_host(host_id, &shellune_core::SecretString::new("hunter2-secret"));
    };
    (view, cx, id, remember)
}

/// Ends the live terminal of `id` the way a server that went away does.
fn lose_remote_session(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the remote terminal exists");
    let tag = cx.update(|_window, app| pane.read(app).tag());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.adopt_events(
                tag,
                vec![SourceEvent::Lost("the channel was closed".to_owned())],
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(matches!(
        session_state(cx, view, id),
        Some(SessionState::Disconnected(_))
    ));
}

/// Answers the attempt `id` is dialling with a server that lets it in.
///
/// The real dial goes to a port nothing serves, so its transport is swapped for a
/// scripted one of the same generation; everything after it is the window's own poll.
fn accept_attempt(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let scripted = shellune_ssh::ScriptedSession::new();
            scripted.push(shellune_ssh::RemoteEvent::Connected);
            scripted.push(shellune_ssh::RemoteEvent::Data(
                b"next process\r\n$ ".to_vec(),
            ));
            view.install_scripted_session(id, scripted, cx);
            view.pump_remote_once(cx);
        });
    });
    cx.run_until_parked();
}

/// The answers a file view receives in a test, and the requests it made.
#[derive(Clone, Default)]
struct FileAnswers(std::sync::Arc<std::sync::Mutex<FileScript>>);

#[derive(Default)]
struct FileScript {
    sent: Vec<shellune_core::BrowseRequest>,
    answers: Vec<shellune_core::BrowseResponse>,
    sent_ops: Vec<shellune_ssh::FileOpRequest>,
    op_answers: Vec<shellune_ssh::FileOpResponse>,
    cancelled_ops: Vec<u64>,
    accepting: bool,
}

impl FileAnswers {
    /// A channel that accepts requests.
    fn accepting() -> Self {
        let answers = Self::default();
        answers.0.lock().expect("a free lock").accepting = true;
        answers
    }

    /// Answers one request with a real-looking directory.
    fn reply(&self, request: u64, path: &str, entries: &[(&str, shellune_core::FileKind)]) {
        let entries = entries
            .iter()
            .filter_map(|(name, kind)| shellune_core::DirEntry::new(*name, *kind, None))
            .collect();
        self.0
            .lock()
            .expect("a free lock")
            .answers
            .push(shellune_core::BrowseResponse::Listed {
                request,
                path: path.to_owned(),
                entries,
            });
    }

    /// Answers one request with the report of a change.
    fn changed(&self, request: u64, outcome: shellune_core::MutationOutcome) {
        self.0
            .lock()
            .expect("a free lock")
            .answers
            .push(shellune_core::BrowseResponse::Changed { request, outcome });
    }

    /// Answers one request with a failure.
    fn fail(&self, request: u64, failure: shellune_core::BrowseFailure) {
        self.0
            .lock()
            .expect("a free lock")
            .answers
            .push(shellune_core::BrowseResponse::Failed { request, failure });
    }

    /// Everything the view asked for so far.
    fn requests(&self) -> Vec<shellune_core::BrowseRequest> {
        self.0.lock().expect("a free lock").sent.clone()
    }
}

impl crate::app::files::BrowseChannel for FileAnswers {
    fn send(&mut self, request: shellune_core::BrowseRequest) -> bool {
        let mut script = self.0.lock().expect("a free lock");
        script.sent.push(request);
        script.accepting
    }

    fn drain(&mut self) -> Vec<shellune_core::BrowseResponse> {
        std::mem::take(&mut self.0.lock().expect("a free lock").answers)
    }

    fn send_op(&mut self, request: shellune_ssh::FileOpRequest) -> bool {
        let mut guard = self.0.lock().expect("a free lock");
        if !guard.accepting {
            return false;
        }
        guard.sent_ops.push(request);
        true
    }

    fn drain_ops(&mut self) -> Vec<shellune_ssh::FileOpResponse> {
        std::mem::take(&mut self.0.lock().expect("a free lock").op_answers)
    }

    fn cancel_op(&mut self, request: u64) {
        self.0
            .lock()
            .expect("a free lock")
            .cancelled_ops
            .push(request);
    }
}

impl FileAnswers {
    fn op_requests(&self) -> Vec<shellune_ssh::FileOpRequest> {
        self.0.lock().expect("a free lock").sent_ops.clone()
    }

    fn reply_op(&self, response: shellune_ssh::FileOpResponse) {
        self.0
            .lock()
            .expect("a free lock")
            .op_answers
            .push(response);
    }
}

/// Mounts the shell on a store holding one host, as the connection tests do.
fn remote_view(cx: &mut TestAppContext) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    remote_view_with_host(cx, |_| {})
}

/// [`remote_view`] with the seeded host adjusted before the window opens it.
fn remote_view_with_host(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&mut HostConfig),
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("files-view");
    let mut host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    configure(&mut host);
    seed(&dir.store(), vec![host]);
    let workspace = Workspace::new();
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    (view, cx)
}

/// Connects the seeded host through a scripted attempt and returns its session.
fn live_remote(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> SessionId {
    click(cx, "nav.hosts");
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"remote ready\r\n$ ".to_vec()),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.pump_remote_once(cx);
        });
    });
    cx.run_until_parked();
    let id = cx
        .update(|_window, app| {
            view.read(app)
                .workspace()
                .sessions()
                .items()
                .iter()
                .find(|session| {
                    session.kind().is_remote() && matches!(session.state(), SessionState::Connected)
                })
                .map(|session| session.id())
        })
        .expect("the remote session is live");
    show_remote_terminal(cx, view, id);
    id
}

/// Shows a remote session's terminal the way a user does: by clicking its tab.
///
/// Coming from the hosts page lands on the workspace. The sessions page reached from
/// the sidebar lists the sessions instead.
fn show_remote_terminal(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, id: SessionId) {
    let index = cx
        .update(|_window, app| view.read(app).open_tabs())
        .iter()
        .position(|tab| *tab == id)
        .expect("the session has a tab");
    // `click` takes a selector that lives for the whole test run.
    let selector: &'static str = Box::leak(format!("session.tab.{index}").into_boxed_str());
    click(cx, selector);
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(id),
        "the tab shows that session"
    );
}

/// Connects the seeded host again and returns the session that is new.
///
/// [live_remote] answers with the first connected session, which is the right answer
/// only while there is one; a test that needs a second one has to say which it already
/// has.
fn live_remote_second(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    known: SessionId,
) -> SessionId {
    live_remote_other(cx, view, known, "hosts.row.0")
}

fn live_remote_other(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    known: SessionId,
    selector: &'static str,
) -> SessionId {
    click(cx, "nav.hosts");
    if selector == "hosts.row.0" {
        click(cx, "hosts.more.0");
        click(cx, "host.menu.connect");
    } else {
        click(cx, selector);
    }
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"second ready\r\n$ ".to_vec()),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.pump_remote_once(cx);
        });
    });
    cx.run_until_parked();
    let id = cx
        .update(|_window, app| {
            view.read(app)
                .workspace()
                .sessions()
                .items()
                .iter()
                .find(|session| {
                    session.id() != known
                        && session.kind().is_remote()
                        && matches!(session.state(), SessionState::Connected)
                })
                .map(|session| session.id())
        })
        .expect("the second remote session is live");
    show_remote_terminal(cx, view, id);
    id
}

/// Applies what the file views reported, the way the poll loop does.
fn pump_files(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.pump_files_for_test(cx);
        });
    });
    cx.run_until_parked();
}

/// Opens the file view of a live session on a directory with two entries.
///
/// The listing comes from a real answer, because a change is only ever asked for
/// inside a directory the server really listed.
fn open_files(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> FileAnswers {
    let answers = FileAnswers::accepting();
    let channel = answers.clone();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(channel), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "session.files");
    answers.reply(
        1,
        "/home/deploy",
        &[
            ("docs", shellune_core::FileKind::Directory),
            ("notes.txt", shellune_core::FileKind::File),
        ],
    );
    pump_files(cx, view);
    answers
}

/// The commands a transfer view sent in a test, and the events it receives.
#[derive(Clone, Default)]
struct TransferAnswers(std::sync::Arc<std::sync::Mutex<TransferScript>>);

#[derive(Default)]
struct TransferScript {
    sent: Vec<shellune_ssh::TransferCommand>,
    events: Vec<shellune_core::TransferEvent>,
    accepting: bool,
}

impl TransferAnswers {
    fn accepting() -> Self {
        let answers = Self::default();
        answers.0.lock().expect("a free lock").accepting = true;
        answers
    }

    fn push(&self, event: shellune_core::TransferEvent) {
        self.0.lock().expect("a free lock").events.push(event);
    }

    fn commands(&self) -> Vec<shellune_ssh::TransferCommand> {
        self.0.lock().expect("a free lock").sent.clone()
    }

    /// The tasks the window asked the connection to start.
    fn starts(&self) -> Vec<shellune_ssh::TransferRequest> {
        self.commands()
            .into_iter()
            .filter_map(|command| match command {
                shellune_ssh::TransferCommand::Start(request) => Some(request),
                _ => None,
            })
            .collect()
    }

    fn decisions(&self) -> Vec<(shellune_core::TransferId, shellune_core::OverwriteChoice)> {
        self.commands()
            .into_iter()
            .filter_map(|command| match command {
                shellune_ssh::TransferCommand::Decide { transfer, choice } => {
                    Some((transfer, choice))
                }
                _ => None,
            })
            .collect()
    }

    fn cancels(&self) -> Vec<shellune_core::TransferId> {
        self.commands()
            .into_iter()
            .filter_map(|command| match command {
                shellune_ssh::TransferCommand::Cancel { transfer } => Some(transfer),
                _ => None,
            })
            .collect()
    }
}

impl crate::app::transfers::TransferChannel for TransferAnswers {
    fn send(&mut self, command: shellune_ssh::TransferCommand) -> bool {
        let mut script = self.0.lock().expect("a free lock");
        script.sent.push(command);
        script.accepting
    }

    fn drain(&mut self) -> Vec<shellune_core::TransferEvent> {
        std::mem::take(&mut self.0.lock().expect("a free lock").events)
    }
}

/// Opens the file view of a live remote session and attaches a transfer channel.
fn open_transfers(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> (FileAnswers, TransferAnswers) {
    let files = open_files(cx, view, id);
    let transfers = TransferAnswers::accepting();
    let channel = transfers.clone();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_transfers_for_test(id, Box::new(channel), cx);
        });
    });
    cx.run_until_parked();
    (files, transfers)
}

/// Presses one keystroke on the window, as a keyboard does, and lets the page settle.
fn press_key(cx: &mut VisualTestContext, keystroke: &str) {
    cx.simulate_keystrokes(keystroke);
    cx.run_until_parked();
}

/// Presses and releases `key`: a focused control acts as the key comes up.
fn tap(cx: &mut VisualTestContext, key: &str) {
    press_key(cx, key);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).expect("a key"),
    });
    cx.run_until_parked();
}

/// Types into the field that holds the keyboard and lets the page settle.
fn type_here(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

fn dialog_view(
    cx: &mut TestAppContext,
    hosts: Vec<HostConfig>,
) -> (Entity<ShelluneView>, &mut VisualTestContext, TempDir) {
    let dir = TempDir::new("host-dialog");
    seed(&dir.store(), hosts);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    click(cx, "nav.hosts");
    (view, cx, dir)
}

/// Fills the dialog for a host on `127.0.0.1:1`, which refuses at once if dialled.
fn fill_new_host(cx: &mut VisualTestContext) {
    click(cx, "hosts.new");
    assert!(
        cx.debug_bounds("hosts.editor").is_some(),
        "the form opens as a dialog"
    );
    type_into(cx, "hosts.field.name", "box");
    type_into(cx, "hosts.field.address", "127.0.0.1");
    clear_field(cx, "hosts.field.port", 2);
    type_into(cx, "hosts.field.port", "1");
    type_into(cx, "hosts.field.user", "ada");
}

/// The calls on `host-<uuid>` entries the store answered.
fn host_entry_accesses(
    secrets: &shellune_storage::MemorySecrets,
) -> Vec<shellune_storage::SecretAccess> {
    secrets
        .accesses()
        .into_iter()
        .filter(shellune_storage::SecretAccess::is_host_entry)
        .collect()
}

/// The vault of `dir`, opened the way this machine opens it.
fn open_vault(
    dir: &TempDir,
    secrets: &shellune_storage::MemorySecrets,
) -> shellune_storage::VaultContent {
    shellune_storage::VaultStore::at(dir.path())
        .open(&shellune_storage::UnsealSource::LocalMachine, secrets)
        .expect("the vault opens")
}

fn layout_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    port
}

/// Wheels a scrollable box by one line, with the pointer over the box.
fn wheel_down(cx: &mut VisualTestContext, container: &'static str) {
    let at = bounds_of(cx, container).center();
    cx.simulate_mouse_move(at, None, Modifiers::default());
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Lines(point(0.0, -1.0)),
        ..Default::default()
    });
    cx.run_until_parked();
}

/// Wheels a scrollable box until `target` is wholly inside the part of it that is on
/// screen.
///
/// A pane one slice tall can only show a card that is taller than itself, so "the whole
/// control is reachable" means the wheel brings all of it into the box, not just its
/// centre (R4).
fn scroll_fully_into_view(
    cx: &mut VisualTestContext,
    container: &'static str,
    target: &'static str,
) {
    for _ in 0..160 {
        let outer = bounds_of(cx, container);
        let bounds = bounds_of(cx, target);
        let top = outer.origin.y - px(0.5);
        let bottom = outer.origin.y + outer.size.height + px(0.5);
        if bounds.origin.y >= top && bounds.origin.y + bounds.size.height <= bottom {
            return;
        }
        assert!(
            bounds.origin.y + bounds.size.height > top,
            "{target} scrolled past {container} without ever being inside it"
        );
        let gap = bounds.origin.y + bounds.size.height - bottom;
        if gap > outer.size.height * 0.5 {
            let at = outer.center();
            cx.simulate_mouse_move(at, None, Modifiers::default());
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: at,
                delta: gpui::ScrollDelta::Lines(point(0.0, -4.0)),
                ..Default::default()
            });
            cx.run_until_parked();
        } else {
            wheel_down(cx, container);
        }
    }
    panic!("{target} never fit inside {container}");
}

/// Wheels a scrollable box down or up until `target` is wholly inside the part of it
/// that is on screen, the way a person scrolls to a control before pressing it.
///
/// Unlike [`scroll_fully_into_view`] this also scrolls back up, so controls above and
/// below the fold can be pressed in any order.
fn scroll_wholly_into_view(
    cx: &mut VisualTestContext,
    container: &'static str,
    target: &'static str,
) {
    for _ in 0..160 {
        let outer = bounds_of(cx, container);
        let bounds = bounds_of(cx, target);
        let top = outer.origin.y - px(0.5);
        let bottom = outer.origin.y + outer.size.height + px(0.5);
        let above = bounds.origin.y < top;
        let below = bounds.origin.y + bounds.size.height > bottom;
        assert!(
            !(above && below),
            "{target} is taller than {container} and can never fit inside it"
        );
        if !above && !below {
            return;
        }
        let gap = if above {
            top - bounds.origin.y
        } else {
            bounds.origin.y + bounds.size.height - bottom
        };
        let step = if gap > outer.size.height * 0.5 {
            4.0
        } else {
            1.0
        };
        let at = outer.center();
        cx.simulate_mouse_move(at, None, Modifiers::default());
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Lines(point(0.0, if above { step } else { -step })),
            ..Default::default()
        });
        cx.run_until_parked();
    }
    panic!("{target} never fit inside {container}");
}

/// Writes the deterministic scale fixture, as a previous run would have left it.
///
/// Five thousand is the number R18 asks the list to stay usable at; the fixture is the
/// same one the capture uses, so the shot and the test describe one list.
fn seed_many(store: &HostStore, count: usize) -> HostBook {
    seed(store, crate::app::hosts::deterministic_hosts(count))
}

/// Asks the window to close the way Windows and Linux do - for real.
///
/// On macOS the window's own close button only hides it (R13), so a test about the
/// question a real close asks drives that path directly instead of through the
/// platform's close, which would hide the window on a Mac runner.
fn request_real_close(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.on_window_should_close(Platform::Windows, cx)
        })
    })
}

/// A saved RDP connection, for the desktop tests.
fn desktop_record(name: &str) -> shellune_core::ConnectionRecord {
    shellune_core::ConnectionRecord::Rdp(
        shellune_core::RdpConfig::new(name, "rdp.example.com", Some("desk"))
            .expect("a valid RDP record"),
    )
}

/// Mounts a scripted desktop surface and drains what its link already holds.
///
/// The polling task waits on the window's timer, which a test cannot advance, so
/// the same call it would make is made here: everything else - the session
/// record, the placement, the tab - goes through the path the application takes.
fn mount_scripted_desktop(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    record: &shellune_core::ConnectionRecord,
    link: ScriptedLink,
) -> SessionId {
    let id = cx.update(|_window, cx| {
        view.update(cx, |view, cx| {
            view.attach_scripted_desktop(record, Box::new(link), cx)
        })
    });
    cx.update(|_window, cx| {
        view.update(cx, |view, cx| {
            if let Some(pane) = view.desktop_of(id).cloned() {
                pane.update(cx, |pane, cx| {
                    pane.pump_once(cx);
                });
            }
        })
    });
    cx.run_until_parked();
    id
}

/// Draws the window once, the way the next frame will.
///
/// A change made from a key or a click is drawn on the frame after the event that
/// caused it, so a test that reads measured bounds has to ask for that frame.
fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

/// The events of a live session with a picture, for the clipboard tests.
fn live_desktop_events() -> Vec<LinkEvent> {
    vec![
        LinkEvent::State {
            state: LinkState::Connected,
            failure: LinkFailure::None,
            detail: 0,
            reason: String::new(),
        },
        LinkEvent::Frame(solid(0, 0, 640, 400, (640, 400), [5, 6, 7, 255])),
    ]
}

/// Everything the pane sent so far.
fn sent(
    log: &std::sync::Arc<std::sync::Mutex<crate::app::desktop::scripted::Log>>,
) -> Vec<DesktopInput> {
    log.lock().expect("the log is not poisoned").inputs.clone()
}

/// Saves an RDP connection on a closed port, with the password typed in the form.
fn save_desktop_password_form(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    protocol: &'static str,
    password: &str,
    remember: bool,
) -> shellune_core::HostId {
    click(cx, "hosts.new");
    click(cx, protocol);
    type_into(cx, "connection.field.address", "127.0.0.1");
    clear_field(cx, "connection.field.port", 4);
    type_into(cx, "connection.field.port", "1");
    type_into(cx, "connection.field.secret", password);
    let current_remember = cx.update(|_window, app| {
        view.read(app)
            .hosts_state()
            .protocol_draft()
            .is_some_and(|draft| draft.remember())
    });
    if current_remember != remember {
        click(cx, "connection.field.remember");
    }
    click(cx, "connection.save");
    cx.update(|_window, app| {
        view.read(app)
            .book()
            .connections()
            .last()
            .map(shellune_core::ConnectionRecord::id)
    })
    .expect("the connection was saved")
}

/// A saved serial connection for the tests.
fn serial_record(name: &str, device: &str) -> shellune_core::ConnectionRecord {
    shellune_core::ConnectionRecord::Serial(
        shellune_core::SerialConfig::new(name, device).expect("a valid serial record"),
    )
}

/// One end of an in-memory serial pair, and the session a pane drives over it.
///
/// The session is the real one - reader thread, writer thread, bounded queue, close -
/// over the in-memory port this crate builds for tests. This machine has no serial
/// device and no virtual pair, so a fake is the only way to move bytes; nothing here is
/// evidence about a UART, a cable or a driver, and no assertion below is written as if
/// it were.
fn scripted_serial() -> (SerialLink, Arc<FakePort>, Arc<FakePort>) {
    let (device, peer) = shellune_serial::testing::fake_pair();
    let session = shellune_serial::testing::session_over(
        Arc::clone(&device),
        shellune_serial::SerialConfig::default(),
    );
    (SerialLink::holding(session), device, peer)
}

/// Writes a backup of `hosts` to `path`, as another machine would have exported it,
/// with the passwords in `secrets` sealed under `passphrase` when one is given.
fn write_backup(
    path: &std::path::Path,
    hosts: Vec<HostConfig>,
    passphrase: Option<&str>,
    secrets: &[(HostId, &str)],
) {
    let mut local = shellune_storage::LocalState::default();
    for host in hosts {
        local
            .hosts
            .apply(&HostEdit::create(host))
            .expect("the host is inserted");
    }
    write_backup_of(
        path,
        &local,
        shellune_storage::Platform::current(),
        passphrase,
        secrets,
    );
}

/// Writes a vault holding these remembered host passwords, sealed for the
/// machine whose store `secrets` is: where a remembered password lives (R1).
fn seed_host_secrets(
    dir: &TempDir,
    secrets: &dyn shellune_storage::SecretStore,
    passwords: &[(HostId, &str)],
) {
    let mut content = shellune_storage::VaultContent::new();
    for (id, secret) in passwords {
        content.set_host_secret(*id, shellune_core::SecretString::new(*secret), "seed");
    }
    shellune_storage::VaultStore::at(dir.path())
        .save_records(
            &content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            shellune_storage::KdfParams::new(8, 1, 1).expect("cheap parameters"),
            secrets,
        )
        .expect("the vault is written");
}

/// Writes a backup of a whole local state, as a machine of `platform` exports it.
fn write_backup_of(
    path: &std::path::Path,
    local: &shellune_storage::LocalState,
    platform: shellune_storage::Platform,
    passphrase: Option<&str>,
    secrets: &[(HostId, &str)],
) {
    // The exporting machine keeps its remembered passwords in its vault (R4).
    let mut vault = shellune_storage::VaultContent::new();
    for (id, secret) in secrets {
        vault.set_host_secret(*id, shellune_core::SecretString::new(*secret), "exporter");
    }
    let mut options = shellune_storage::ExportOptions::new(platform);
    options.kdf = shellune_storage::KdfParams::new(8, 1, 1).expect("a cheap cost is accepted");
    if let Some(passphrase) = passphrase {
        options = options.with_passphrase(shellune_core::SecretString::new(passphrase));
    }
    shellune_storage::ShelluneData::export_from_vault(local, &options, Some(&vault), None)
        .expect("the backup is made")
        .document
        .write_to(path)
        .expect("the backup is written");
}

/// The names of the saved hosts the window shows, sorted.
fn host_names(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_window, app| {
        let mut names: Vec<String> = view
            .read(app)
            .book()
            .hosts()
            .iter()
            .map(|host| host.name().to_owned())
            .collect();
        names.sort();
        names
    })
}

/// Which backup dialog is open, and at what stage.
fn backup_stage(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<&'static str> {
    cx.update(|_window, app| view.read(app).backup_stage())
}

/// Reads a backup file as if the file chooser had returned it.
fn read_backup(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, path: &std::path::Path) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.read_backup_for_test(path, cx));
    });
    cx.run_until_parked();
}

/// A window over `dir` whose credential store the test holds, on `destination`.
fn sync_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
    destination: Destination,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(destination);
    let store = dir.store();
    let secrets: Arc<dyn shellune_storage::SecretStore> = secrets.clone();
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_secrets_for_test(cx, workspace, store, secrets)
    });
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    (view, cx)
}

fn toggle_favorite(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: HostId) {
    cx.update(|_window, app| view.update(app, |view, cx| view.toggle_favorite(id, cx)));
    cx.run_until_parked();
}

/// The window's update calls over a real updater that talks to a loopback server.
///
/// The check, the download and its signature check are the crate's own. The installer
/// can be replaced by a fixed outcome - the Windows installer must not really start
/// inside a test - and a restart is only recorded. Everything else, the portable swap
/// included, is the real thing on files in a temporary folder.
struct TestUpdates {
    updater: shellune_update::Updater,
    installer: Option<shellune_update::InstallOutcome>,
    /// Runs when the install is called, and its answers are kept: what was on disk at
    /// that moment.
    probe: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    probed: std::sync::Mutex<Vec<bool>>,
    relaunched: std::sync::Mutex<Vec<shellune_update::RestartTarget>>,
}

impl TestUpdates {
    fn new(updater: shellune_update::Updater) -> Self {
        Self {
            updater,
            installer: None,
            probe: None,
            probed: std::sync::Mutex::new(Vec::new()),
            relaunched: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl crate::app::update::UpdateBackend for TestUpdates {
    fn route(&self) -> shellune_update::InstallRoute {
        self.updater.route().clone()
    }

    fn check(&self) -> Result<shellune_update::CheckOutcome, shellune_update::UpdateError> {
        self.updater.check()
    }

    fn download(
        &self,
        release: &shellune_update::Release,
        progress: &mut dyn FnMut(shellune_update::DownloadProgress),
    ) -> Result<shellune_update::DownloadedUpdate, shellune_update::UpdateError> {
        self.updater.download(release, progress)
    }

    fn install(
        &self,
        update: &shellune_update::DownloadedUpdate,
    ) -> Result<shellune_update::InstallOutcome, shellune_update::UpdateError> {
        if let Some(probe) = &self.probe {
            self.probed.lock().expect("the record").push(probe());
        }
        match &self.installer {
            // The Windows installer is not started inside a test; the file it would
            // start is the verified download.
            Some(outcome) => {
                assert!(update.path().is_file(), "the verified file is there");
                Ok(outcome.clone())
            }
            None => self.updater.install(update),
        }
    }

    fn relaunch(&self, target: &shellune_update::RestartTarget) -> std::io::Result<()> {
        self.relaunched
            .lock()
            .expect("the record")
            .push(target.clone());
        Ok(())
    }

    fn clean_up(&self) {
        self.updater.clean_downloads();
        crate::app::update::clean_portable_leftovers(self.updater.route());
    }
}

/// A window on `destination` over `dir`, updating through `backend`.
fn update_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    backend: Arc<TestUpdates>,
    destination: Destination,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(destination);
    let store = dir.store();
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_update_for_test(cx, workspace, store, backend)
    });
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    (view, cx)
}

/// A window on the settings page over stores the test holds, so a vault can be
/// seeded before the window exists and read back after it is gone.
fn vault_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(Destination::Settings);
    let store = dir.store();
    let secrets: Arc<dyn shellune_storage::SecretStore> = secrets.clone();
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_secrets_for_test(cx, workspace, store, secrets)
    });
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    (view, cx)
}

/// Writes a vault file holding one accepted identity and one shared password,
/// sealed for the machine whose store `secrets` is: what a device that has
/// used its vault for a while starts from.
fn seed_vault(dir: &TempDir, secrets: &Arc<shellune_storage::MemorySecrets>) {
    let mut content = shellune_storage::VaultContent::new();
    let mut trust = shellune_storage::HostTrust::new();
    let key = shellune_storage::HostKey::new(
        "ssh-ed25519".to_owned(),
        "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        "AAAAfixture-identity".to_owned(),
    )
    .expect("a fixture identity is well formed");
    trust
        .accept("web.example.com", 22, &key, 1_700_000_000)
        .expect("the identity is accepted");
    content.set_trust(trust);
    content
        .insert_credential(shellune_storage::VaultCredentialRecord::new(
            shellune_core::CredentialMeta::new(
                shellune_core::CredentialId::new(),
                "Prod login".to_owned(),
                Some("deploy".to_owned()),
                shellune_core::VaultRecordVersion::new(1, "seed"),
            ),
            shellune_core::SecretString::new("shared-secret-value"),
        ))
        .expect("the credential is inserted");
    shellune_storage::VaultStore::at(dir.path())
        .save_records(
            &content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            shellune_storage::KdfParams::new(8, 1, 1).expect("cheap parameters"),
            secrets.as_ref(),
        )
        .expect("the vault is written");
}

fn sent_bytes(pane: &Entity<TerminalPane>, cx: &mut VisualTestContext) -> Vec<u8> {
    cx.update(|_window, app| pane.read(app).sent().to_vec())
}

/// Builds one live approval prompt the way the MCP server hands it to the window,
/// without a client: the returned future is the waiting tool call, so keeping it alive
/// keeps the prompt live, and polling it reads the decision.
fn mcp_injected_approval(
    operation: shellune_mcp::ApprovalOperation,
    timeout_secs: u64,
) -> (
    shellune_mcp::PendingApproval,
    shellune_mcp::BoxFuture<
        'static,
        Result<shellune_mcp::ApprovalDecision, shellune_mcp::ApprovalError>,
    >,
) {
    use shellune_mcp::ApprovalGate as _;
    let (gate, mut receiver) = shellune_mcp::approval_channel();
    let gate: &'static shellune_mcp::ChannelApprovalGate = Box::leak(Box::new(gate));
    let mut call = gate.request_approval(shellune_mcp::ApprovalRequest {
        request_id: uuid::Uuid::new_v4(),
        caller: shellune_mcp::McpCallerInfo {
            client_name: "claude-code".to_owned(),
            client_version: Some("1.2.3".to_owned()),
            session_id: "mcp-session".to_owned(),
        },
        operation,
        timeout_secs,
    });
    let mut poll_cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(call.as_mut().poll(&mut poll_cx).is_pending());
    let pending = receiver.try_recv().expect("the prompt reached the window");
    (pending, call)
}

/// The decision a waiting injected tool call received, if any yet.
fn mcp_injected_decision(
    call: &mut shellune_mcp::BoxFuture<
        'static,
        Result<shellune_mcp::ApprovalDecision, shellune_mcp::ApprovalError>,
    >,
) -> Option<Result<shellune_mcp::ApprovalDecision, shellune_mcp::ApprovalError>> {
    let mut poll_cx = std::task::Context::from_waker(std::task::Waker::noop());
    match call.as_mut().poll(&mut poll_cx) {
        std::task::Poll::Ready(decision) => Some(decision),
        std::task::Poll::Pending => None,
    }
}

/// Seeds `ai_providers.json` and a Vault v4 file holding the given AI provider
/// API keys under the local machine unseal secret.
fn seed_ai_providers_and_vault(
    dir: &TempDir,
    secrets: &dyn shellune_storage::SecretStore,
    providers: &shellune_core::AiProviderBook,
    keys: &[(shellune_core::AiProviderId, &str)],
) {
    shellune_storage::AiProviderStore::at(dir.path())
        .save(providers)
        .expect("ai_providers.json saved");
    let store = shellune_storage::VaultStore::at(dir.path());
    let mut content = match store.open(&shellune_storage::UnsealSource::LocalMachine, secrets) {
        Ok(content) => content,
        Err(shellune_storage::VaultStoreError::Missing { .. }) => {
            shellune_storage::VaultContent::new()
        }
        Err(error) => panic!("failed to open local vault: {error}"),
    };
    for (id, key) in keys {
        content.set_ai_secret(*id, shellune_core::SecretString::new(*key), "local-device");
    }
    let kdf = shellune_storage::KdfParams::new(8, 1, 1).expect("cheap test KDF");
    store
        .save(
            &content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            kdf,
            secrets,
        )
        .expect("local vault saved");
}

/// Seeds `names.len()` key-less AI providers at `base_url` before a window opens, and
/// returns their ids in order.
fn seed_plain_ai_providers(
    dir: &TempDir,
    names: &[&str],
    base_url: &str,
) -> Vec<shellune_core::AiProviderId> {
    let mut book = shellune_core::AiProviderBook::new();
    let ids = names
        .iter()
        .map(|name| {
            book.create(
                *name,
                shellune_core::AiProtocol::OpenAiCompatible,
                base_url,
                format!("{name}-model"),
                false,
                false,
            )
            .expect("provider created")
        })
        .collect();
    shellune_storage::AiProviderStore::at(dir.path())
        .save(&book)
        .expect("save providers");
    ids
}

/// How long a test waits on the mock AI stream. Each wait returns as soon as its
/// condition holds; the bound only has to outlast a loaded CI runner, where the
/// 200 ms-per-chunk mock replies took longer than five seconds on macOS.
const AI_STREAM_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Waits for the AI panel's streaming request to end.
fn wait_for_ai_stream(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if !cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()),
        "the streaming request ended"
    );
}

/// The bytes of every data file a refused save could have touched.
fn guarded_files(dir: &TempDir) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    [
        shellune_storage::FILE_NAME,
        shellune_storage::GROUP_FILE_NAME,
        shellune_storage::FORWARD_FILE_NAME,
        shellune_storage::SNIPPETS_FILE_NAME,
    ]
    .into_iter()
    .map(|name| {
        let path = dir.path().join(name);
        let bytes = std::fs::read(&path).ok();
        (path, bytes)
    })
    .collect()
}

fn refusal(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_window, app| view.read(app).data_write_refused_for_test())
}

/// One tab of three scripted SSH panes and one RDP pane, laid out
/// `ssh | (ssh | (ssh / rdp))`, with the keyboard in the first SSH pane.
///
/// The scripts are handed back with the panes: a script that is dropped ends its
/// session, and these sessions have to stay live for as long as the test types.
struct BroadcastTab<'a> {
    view: Entity<ShelluneView>,
    cx: &'a mut VisualTestContext,
    ssh: Vec<SessionId>,
    panes: Vec<Entity<TerminalPane>>,
    desktop: SessionId,
    desktop_log: std::sync::Arc<std::sync::Mutex<crate::app::desktop::scripted::Log>>,
    _scripts: Vec<shellune_ssh::ScriptedSession>,
}

fn broadcast_tab(cx: &mut TestAppContext) -> BroadcastTab<'_> {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let host = HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("a valid host");
    let mut ssh = Vec::new();
    let mut scripts = Vec::new();
    for index in 0..3 {
        let mut script = shellune_ssh::ScriptedSession::new();
        let session = script.take_session();
        scripts.push(script);
        let id = cx.update(|_window, app| {
            view.update(app, |view, cx| {
                if index > 0 {
                    assert!(
                        view.workspace_mut_for_test()
                            .arm_split(SplitAxis::LeftRight)
                    );
                }
                view.attach_live_remote_session_for_test(&host, session, cx)
            })
        });
        ssh.push(id);
        cx.run_until_parked();
    }
    cx.update(|_window, app| {
        view.update(app, |view, _cx| {
            assert!(
                view.workspace_mut_for_test()
                    .arm_split(SplitAxis::TopBottom)
            );
        });
    });
    let (link, desktop_log) = ScriptedLink::new(live_desktop_events());
    let desktop = mount_scripted_desktop(&view, cx, &desktop_record("desk"), link);
    let panes: Vec<Entity<TerminalPane>> = ssh
        .iter()
        .map(|id| {
            cx.update(|_window, app| view.read(app).pane_of(*id).cloned())
                .expect("an SSH pane has a terminal")
        })
        .collect();
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len()),
        1,
        "the four panes share one tab"
    );
    focus_broadcast_pane(cx, &view, ssh[0]);
    BroadcastTab {
        view,
        cx,
        ssh,
        panes,
        desktop,
        desktop_log,
        _scripts: scripts,
    }
}

/// Puts the keyboard in the pane of `id`, as a click on it does.
fn focus_broadcast_pane(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, id: SessionId) {
    cx.update(|window, app| {
        view.update(app, |view, cx| view.activate(id, cx));
        let focus = view
            .read(app)
            .pane_of(id)
            .map(|pane| pane.read(app).focus_handle().clone())
            .expect("the session has a terminal");
        window.focus(&focus);
    });
    cx.run_until_parked();
}

/// The bytes one pane has sent so far, as text.
fn typed(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> String {
    cx.update(|_window, app| String::from_utf8_lossy(pane.read(app).sent()).into_owned())
}

/// The members of the broadcast of the tab on screen.
fn broadcast_members(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Vec<SessionId> {
    cx.update(|_window, app| {
        let view = view.read(app);
        view.workspace()
            .layout()
            .active_tab_id()
            .map(|tab| view.broadcast_members_for_test(tab))
            .unwrap_or_default()
    })
}

/// The default shortcut that starts and stops broadcast input on this platform.
fn broadcast_key() -> String {
    Keymap::defaults(Platform::current())
        .keystroke("broadcast.toggle")
        .expect("broadcast input has a default shortcut")
        .to_owned()
}

fn screen(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> String {
    cx.update(|_window, app| pane.read(app).visible_text().join("\n"))
}

mod ai_mention_diff_ux;
mod ai_ux;
mod backup_sync;
mod backup_ux;
mod batch;
mod close_ux;
mod connection_ux;
mod desktop;
mod file_search;
mod foundation_ux;
mod home_list_ux;
mod host_dialog_ux;
mod host_identity;
mod hosts;
mod inband;
mod inline_ai_ux;
mod keyboard;
mod mcp;
mod menus_redesign_ux;
mod monitor_ux;
mod paste_ux;
mod reconnect;
mod sftp_ux;
mod shell_chrome_ux;
mod side_panels_ux;
mod tabs_panes_ux;
mod terminal;
mod terminal_linkage_ux;
mod terminal_ops_ux;
mod tool_policy_ux;
mod transfer_queue;
mod transfers;
mod trusted_hosts;
mod tunnels;
mod updates_startup;
mod vault;
mod vault_library;
mod windows;
mod workspace_polish_ux;
