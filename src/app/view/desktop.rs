//! The desktop pane: the window's side of an RDP or VNC session (R8, R10,
//! R17-R20, R23).
//!
//! The pane owns no protocol logic. It draws one BGRA canvas with the fit GPUI
//! itself uses, maps the pointer through the inverse of that same fit, queues what
//! the user does and hands the queue to the link in order. Everything with a rule
//! worth testing lives in [crate::app::desktop]; what lives here is the window:
//! layout, focus, key and pointer events, the status card and the certificate
//! question.

use std::{ops::Range, rc::Rc, sync::Arc};

use gpui::prelude::*;
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    FocusHandle, ImageFormat, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, RenderImage,
    ScrollDelta, ScrollWheelEvent, SharedString, Subscription, UTF16Selection, Window, canvas, div,
    img, px,
};
use shellune_core::SessionFailure;
use shellune_desktop::PointerShape;

use crate::app::components::{self, Variant};
use crate::app::copy::{Locale, Strings};
use crate::app::desktop::{
    ALT_LEFT, AudioState, Availability, Buttons, CONTROL_LEFT, ClipboardEntry, ClipboardKind,
    ClipboardTypeError, DESKTOP_POLL_INTERVAL, DESKTOP_TILE, DesktopLink, DesktopSurface,
    DesktopTarget, DesktopZoom, DriveProblem, InputQueue, KeyCodes, LinkEvent, LinkFailure,
    LinkState, NativeLink, Notice, SHIFT_LEFT, SpecialKeyCombo, availability, clamp_pan,
    content_rect_in, encryption_note, in_controls_reveal_zone, key_codes,
    prepare_clipboard_type_text, to_remote_in,
};
use crate::app::desktop_clipboard;
use crate::app::icons::{self, Icon};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Elevated, Metrics, Tone, palette, spacing};

#[cfg(all(target_os = "macos", not(test)))]
mod mac_hotkeys {
    use std::{ffi::c_void, ptr::NonNull};
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn PushSymbolicHotKeyMode(options: u32) -> *mut c_void;
        fn PopSymbolicHotKeyMode(token: *mut c_void);
    }

    /// The Carbon mode stack is main-thread-only. The pane owns its token
    /// while it has keyboard focus and Carbon limits it to the foreground app.
    pub(super) struct Capture(NonNull<c_void>);
    impl Capture {
        pub(super) fn acquire() -> Option<Self> {
            // kHIHotKeyModeAllDisabledExceptUniversalAccess.
            NonNull::new(unsafe { PushSymbolicHotKeyMode(2) }).map(Self)
        }
    }
    impl Drop for Capture {
        fn drop(&mut self) {
            unsafe { PopSymbolicHotKeyMode(self.0.as_ptr()) };
        }
    }
}

/// The size a session asks for before the window has measured anything.
///
/// A remote desktop negotiates its size at connect time, so the first ask is the
/// size of the window this build opens with; the pane renegotiates as soon as it
/// knows the space it really has.
pub const FIRST_DESKTOP_SIZE: (u32, u32) = (1280, 720);

/// The widest the notice strip over a picture grows, before text scale.
const NOTICE_WIDTH: f32 = 420.0;

/// The room the zoom step's words take between the two zoom buttons, before text
/// scale: "100%" and "Fit" / "适应窗口" in either language, so the buttons do not move.
const ZOOM_LABEL_WIDTH: f32 = 72.0;

/// How long the floating desktop toolbar stays visible without being hovered
/// before automatically leaving the element tree (R2).
const CONTROLS_AUTO_HIDE_DELAY: std::time::Duration = std::time::Duration::from_millis(2500);

/// Number of characters sent per chunk when typing clipboard text as keystrokes (R7).
const TYPE_CLIPBOARD_CHUNK_CHARS: usize = 16;

/// Delay between chunks while typing clipboard text as keystrokes so remote input
/// queues and lock-screen fields process characters reliably without drops (R7).
const TYPE_CLIPBOARD_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);

/// Active chunked "Type clipboard as keystrokes" streaming state (R7).
struct TypeClipboardState {
    chars: Vec<char>,
    offset: usize,
    token: u64,
}

/// One control of the floating toolbar, in the left-to-right order the keyboard
/// cursor visits them (R2).
///
/// The keyboard cursor is the same set the pointer sees: nothing keyboard-only,
/// nothing pointer-only, so an activation is the same action from either side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolbarControl {
    /// Zoom one step out.
    ZoomOut,
    /// The zoom readout: the switch between fitting the window and 100%.
    ZoomToggle,
    /// Zoom one step in.
    ZoomIn,
    /// The special keys menu.
    SpecialKeys,
    /// Copy a screenshot of the picture.
    Screenshot,
    /// Save a PNG screenshot of the picture to disk.
    ScreenshotSave,
    /// Type clipboard text as remote keystrokes.
    TypeClipboard,
    /// Mute or unmute remote desktop audio playback (R8).
    AudioMute,
    /// Dial the session again.
    Reconnect,
    /// Enter or leave full screen.
    Fullscreen,
    /// Fold the bar away.
    Collapse,
}

impl ToolbarControl {
    /// Every control, in the bar's left-to-right order.
    const ORDER: [Self; 11] = [
        Self::ZoomOut,
        Self::ZoomToggle,
        Self::ZoomIn,
        Self::SpecialKeys,
        Self::Screenshot,
        Self::ScreenshotSave,
        Self::TypeClipboard,
        Self::AudioMute,
        Self::Reconnect,
        Self::Fullscreen,
        Self::Collapse,
    ];

    /// The selector the control carries in the element tree, for the tests.
    #[must_use]
    pub(crate) fn selector(self) -> &'static str {
        match self {
            Self::ZoomOut => "desktop.zoom.out",
            Self::ZoomToggle => "desktop.zoom.fit",
            Self::ZoomIn => "desktop.zoom.in",
            Self::SpecialKeys => "desktop.special_keys",
            Self::Screenshot => "desktop.screenshot",
            Self::ScreenshotSave => "desktop.screenshot.save",
            Self::TypeClipboard => "desktop.type_clipboard",
            Self::AudioMute => "desktop.audio",
            Self::Reconnect => "desktop.reconnect",
            Self::Fullscreen => "desktop.fullscreen",
            Self::Collapse => "desktop.controls.collapse",
        }
    }
}

/// Whether a certificate question is still waiting for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CertificateQuestion {
    request_id: u32,
    host: String,
    subject: String,
    issuer: String,
    fingerprint: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitialClipboard {
    WaitingForPicture,
    Deferred,
    Ready,
}

struct SignIn {
    cancel_focus: FocusHandle,
    connect_focus: FocusHandle,
    save_focus: FocusHandle,
    user: Option<gpui::Entity<TextField>>,
    password: gpui::Entity<TextField>,
    save: bool,
    focus_pending: bool,
    rejection: Option<String>,
}

/// Actions a [`DesktopPane`] asks the enclosing window to perform.
pub enum DesktopPaneRequest {
    /// Reconnect this desktop session.
    Reconnect,
    /// Show a toast notification in the window.
    Toast {
        /// Toast tone.
        tone: Tone,
        /// Toast headline.
        title: String,
    },
    /// Persist the credentials entered in the inline sign-in form.
    SaveCredentials {
        /// Optional updated username.
        user: Option<String>,
        /// Password to store in the vault.
        password: shellune_core::SecretString,
    },
}

impl gpui::EventEmitter<DesktopPaneRequest> for DesktopPane {}

/// Where a desktop pane is in its own terms (R17).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopPhase {
    /// The pane has not been started.
    NotStarted,
    /// The link is dialling, authenticating or waiting for a decision.
    Connecting,
    /// Frames and input flow.
    Live,
    /// The session ended, with the reason it states.
    Ended(SessionFailure),
}

impl DesktopPhase {
    /// Whether the pane still needs to poll the link for frames and state changes.
    #[must_use]
    pub fn wants_poll(&self) -> bool {
        matches!(self, Self::Connecting | Self::Live)
    }

    /// Whether the pane sends user input to the remote side (only while live).
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        matches!(self, Self::Live)
    }

    /// The failure the pane states, when it ended.
    #[must_use]
    pub fn failure(&self) -> Option<SessionFailure> {
        match self {
            Self::Ended(failure) => Some(failure.clone()),
            _ => None,
        }
    }
}

/// How far the connection has come, in the words the status card uses (R19).
///
/// R19 asks for the steps between opening a socket and showing a picture to be
/// visible, not folded into one "connecting" word. They are derived from what the
/// link actually reports: the dialling state, the certificate question the server
/// asks, the answer that starts the sign-in, and the moment the session says it is
/// connected while no picture has arrived yet. A step a server never takes is never
/// claimed - a VNC server that asks for neither a certificate nor a password has no
/// such step to show - and a failure stays at the step it happened on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopStage {
    /// Nothing has been started.
    NotStarted,
    /// The socket is being opened and the protocols are being greeted.
    Connecting,
    /// The server asked about its certificate and is waiting for the answer.
    VerifyingCertificate,
    /// The credentials went out and the server is deciding.
    Authenticating,
    /// The server accepted the session and the desktop is being built.
    Establishing,
}

impl DesktopStage {
    /// The one line the status card says while the pane is on this step.
    #[must_use]
    pub fn headline(&self, strings: &crate::app::copy::Strings) -> &'static str {
        match self {
            Self::NotStarted | Self::Connecting => strings.desktop_stage_connecting,
            Self::VerifyingCertificate => strings.desktop_stage_certificate,
            Self::Authenticating => strings.desktop_stage_signing_in,
            Self::Establishing => strings.desktop_stage_establishing,
        }
    }
}

/// Something the pane tells the user about a session beside its state (R1-R5).
///
/// Each is shown once per session: a server that refuses the clipboard refuses it on
/// every paste, and saying so every time would bury the picture under one sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopNotice {
    /// The server does not allow the clipboard.
    ClipboardRefused,
    /// The VNC server's clipboard takes only Latin-1 text.
    ClipboardLatin1,
    /// Clipboard text over the bound was cut.
    TextTooLarge,
    /// A clipboard image over the bound was left out.
    ImageTooLarge,
    /// The mapped folder could not be offered.
    DriveUnavailable,
    /// The server did not take the mapped folder.
    DriveRefused,
}

impl DesktopNotice {
    /// The notice a backend report is, or `None` for one the pane does not show.
    fn of(notice: Notice) -> Option<Self> {
        Some(match notice {
            Notice::ClipboardRefused => Self::ClipboardRefused,
            Notice::ClipboardLatin1Only => Self::ClipboardLatin1,
            Notice::ClipboardTooLarge(ClipboardKind::Text) => Self::TextTooLarge,
            Notice::ClipboardTooLarge(ClipboardKind::Png | ClipboardKind::Dib) => {
                Self::ImageTooLarge
            }
            Notice::DriveUnavailable(_) => Self::DriveUnavailable,
            Notice::DriveRefused(_) => Self::DriveRefused,
            Notice::ClipboardReady | Notice::Unknown(_) => return None,
        })
    }

    /// The selector of the line that says it, for the tests.
    #[must_use]
    pub fn selector(self) -> &'static str {
        match self {
            Self::ClipboardRefused => "desktop.notice.clipboard_refused",
            Self::ClipboardLatin1 => "desktop.notice.clipboard_latin1",
            Self::TextTooLarge => "desktop.notice.text_too_large",
            Self::ImageTooLarge => "desktop.notice.image_too_large",
            Self::DriveUnavailable => "desktop.notice.drive_unavailable",
            Self::DriveRefused => "desktop.notice.drive_refused",
        }
    }
}

/// The reason a proxied desktop session ended with, led by the side that failed
/// (R5), or `None` when the reason is shown as it is.
///
/// * When the proxy could not carry the connection, its own error leads, whatever
///   the session reported after its socket closed: the proxy is what to fix.
/// * Otherwise the proxy did its part, and a connection, transport or protocol
///   failure with a reason of its own happened at the host behind it.
/// * An ending that is not a failure of the host - the user cancelled, refused the
///   certificate, a session closing without a reason, a local limit - names no side:
///   blaming the host for a user's own choice would send them to the wrong place.
fn proxied_failure_reason(
    locale: Locale,
    failure: LinkFailure,
    reason: &str,
    proxy_failure: Option<shellune_ssh::ConnectError>,
) -> Option<String> {
    use crate::app::remote::FailurePhase;
    if let Some(error) = proxy_failure {
        let phase = FailurePhase::of(&error).unwrap_or(FailurePhase::Proxy);
        return Some(format!("{}: {error}", phase.title(locale)));
    }
    let at_host = matches!(
        failure,
        LinkFailure::Connect
            | LinkFailure::Tls
            | LinkFailure::Io
            | LinkFailure::Protocol
            | LinkFailure::RemoteClosed
    );
    let reason = reason.trim();
    (at_host && !reason.is_empty())
        .then(|| format!("{}: {reason}", FailurePhase::Target.title(locale)))
}

/// The sentence a notice is shown with.
fn notice_text(notice: Notice, strings: &Strings) -> String {
    match notice {
        Notice::ClipboardRefused => strings.desktop_notice_clipboard_refused.to_owned(),
        Notice::ClipboardLatin1Only => strings.desktop_notice_clipboard_latin1.to_owned(),
        Notice::ClipboardTooLarge(ClipboardKind::Text) => {
            strings.desktop_notice_text_too_large.to_owned()
        }
        Notice::ClipboardTooLarge(_) => strings.desktop_notice_image_too_large.to_owned(),
        Notice::DriveUnavailable(problem) => {
            let reason = match problem {
                DriveProblem::Missing => strings.desktop_drive_missing,
                DriveProblem::NotAFolder => strings.desktop_drive_not_a_folder,
                DriveProblem::NotAbsolute => strings.desktop_drive_not_absolute,
                DriveProblem::TooLong => strings.desktop_drive_too_long,
                DriveProblem::NoAccess => strings.desktop_drive_no_access,
                DriveProblem::NotAdded => strings.desktop_drive_not_added,
                DriveProblem::Other(_) => strings.desktop_drive_other,
            };
            strings
                .desktop_notice_drive_unavailable
                .replace("{reason}", reason)
        }
        Notice::DriveRefused(_) => strings.desktop_notice_drive_refused.to_owned(),
        Notice::ClipboardReady | Notice::Unknown(_) => String::new(),
    }
}

/// The modifiers the remote side holds for a key pressed with these held here.
///
/// On macOS Command is where Control is elsewhere: Cmd+V and Cmd+C mean to a
/// Windows or Linux desktop what Ctrl+V and Ctrl+C mean, so they reach it as those.
/// The Windows key is not forwarded: a press the remote side reads alone opens its
/// start menu.
fn remote_modifiers(modifiers: &Modifiers) -> [(KeyCodes, bool); 3] {
    let control = shortcut_modifier_held(modifiers);
    [
        (CONTROL_LEFT, control),
        (ALT_LEFT, modifiers.alt),
        (SHIFT_LEFT, modifiers.shift),
    ]
}

/// Whether the modifier of copy and paste shortcuts is held: Control, and on macOS
/// Command as well.
fn shortcut_modifier_held(modifiers: &Modifiers) -> bool {
    modifiers.control || (cfg!(target_os = "macos") && modifiers.platform)
}

/// The ASCII character a US keyboard key produces with `shift` held or released.
fn us_layout_char(key: char, shift: bool) -> Option<char> {
    if key.is_ascii_alphabetic() {
        return Some(if shift {
            key.to_ascii_uppercase()
        } else {
            key.to_ascii_lowercase()
        });
    }
    const PAIRS: [(char, char); 21] = [
        ('1', '!'),
        ('2', '@'),
        ('3', '#'),
        ('4', '$'),
        ('5', '%'),
        ('6', '^'),
        ('7', '&'),
        ('8', '*'),
        ('9', '('),
        ('0', ')'),
        ('-', '_'),
        ('=', '+'),
        ('[', '{'),
        (']', '}'),
        (';', ':'),
        ('\'', '"'),
        ('`', '~'),
        ('\\', '|'),
        (',', '<'),
        ('.', '>'),
        ('/', '?'),
    ];
    for (plain, shifted) in PAIRS {
        if key == plain {
            return Some(if shift { shifted } else { plain });
        }
        if key == shifted {
            return Some(shifted);
        }
    }
    None
}

/// Whether a plain keystroke should pass through `on_key_down` un-stopped so
/// GPUI forwards it to the platform input method (`NSTextInputContext` /
/// `TranslateMessage` / `EntityInputHandler`), enabling OS IME composition and
/// dead-key input.
///
/// Shortcuts (Control, Alt, Command or Function), navigation/editing/function
/// keys, numpad keys and plain Space (outside an active composition) return
/// `false` so they travel immediately on the scancode path.
fn defers_to_input_handler(keystroke: &gpui::Keystroke) -> bool {
    if keystroke.modifiers.control
        || keystroke.modifiers.alt
        || keystroke.modifiers.platform
        || keystroke.modifiers.function
    {
        return false;
    }
    if keystroke.key == "space" {
        return false;
    }
    if keystroke.key.chars().count() == 1 {
        return true;
    }
    keystroke
        .key_char
        .as_deref()
        .is_some_and(|text| !text.is_empty() && !text.chars().all(char::is_control))
}

/// Whether a plain ASCII keystroke produced a different ASCII character than
/// the US keyboard layout would for the same physical key and shift state
/// (for example German `Shift+2` producing `"` instead of `@`).
fn keystroke_mismatches_us_layout(keystroke: &gpui::Keystroke) -> bool {
    let Some(text) = keystroke.key_char.as_deref() else {
        return false;
    };
    if keystroke.key.len() != 1 || text.len() != 1 {
        return false;
    }
    let (Some(key_ch), Some(out_ch)) = (keystroke.key.chars().next(), text.chars().next()) else {
        return false;
    };
    if key_ch.eq_ignore_ascii_case(&out_ch) {
        return false;
    }
    us_layout_char(key_ch, keystroke.modifiers.shift).is_some_and(|expected| expected != out_ch)
}

/// One remote desktop on screen.
pub struct DesktopPane {
    target: DesktopTarget,
    availability: Availability,
    focus: FocusHandle,
    link: Option<Box<dyn DesktopLink>>,
    surface: DesktopSurface,
    pointer_shape: Option<PointerShape>,
    pointer_image: Option<Arc<RenderImage>>,
    #[cfg(target_os = "macos")]
    native_cursor: Option<(f32, gpui::BitmapCursor)>,
    pointer_dirty: bool,
    #[cfg(test)]
    presented_cursor: CursorStyle,
    input: InputQueue,
    /// Pending IME pre-edit text while an input method is composing.
    marked: Option<String>,
    /// Whether the most recent deferred keydown produced a non-US remapped ASCII
    /// character so `replace_text_in_range` routes it through Unicode input.
    pending_unicode_ascii: bool,
    phase: DesktopPhase,
    /// The step of the connection the status card names (R19).
    stage: DesktopStage,
    /// Progress deadline for the current dial or automatic reconnect.
    connection_wait: Option<crate::app::ConnectionWait>,
    /// Last elapsed second displayed while waiting for a real connection.
    wait_seconds: Option<u64>,
    /// The step the session stopped on, kept so the reason can name it.
    failed_stage: Option<DesktopStage>,
    /// How the picture is scaled into the pane (R18).
    zoom: DesktopZoom,
    /// How far a picture larger than the pane is panned, in window pixels.
    pan: (f32, f32),
    /// Whether this pane asked the window to fill the screen (R18).
    fullscreen: bool,
    /// The space the picture is drawn in, measured from the last painted frame.
    viewport: Option<Bounds<Pixels>>,
    /// The size last asked of the protocol, so a resize is sent once.
    asked_size: (u32, u32),
    asked_scale: u32,
    pending_dial: Option<Option<shellune_core::SecretString>>,
    /// The password of the proxy the connection is carried through, read from the
    /// vault when the session was started (R5). Kept for the pane's own retries -
    /// a sign-in typed after a refusal dials the same proxy - and never drawn.
    proxy_secret: Option<shellune_core::SecretString>,
    /// The last remote pixel a motion reported, so movement inside one pixel is not
    /// sent twice.
    last_sent: Option<(u16, u16)>,
    /// Fractional wheel steps from a precision touchpad.
    wheel_remainder: [f32; 2],
    certificate: Option<CertificateQuestion>,
    certificate_store: shellune_storage::TrustStore,
    previous_pin: Option<String>,
    remember_certificate: bool,
    pin_error: Option<String>,
    sign_in: Option<SignIn>,
    provided_password: bool,
    certificate_remember_focus: FocusHandle,
    certificate_reject_focus: FocusHandle,
    certificate_trust_focus: FocusHandle,
    /// What the protocol layer said about why it ended, kept verbatim.
    layer_reason: Option<String>,
    /// What the last start was handed to sign in with, for the tests that prove the
    /// password reaches the link. `None` until a start; `Some(None)` is "no password".
    #[cfg(test)]
    started_password: Option<Option<String>>,
    /// Whether the pointer is over the pane, which is when the controls over the
    /// picture are drawn. A bar that is always there covers a remote screen whose
    /// colours are not ours, and the corner it sits in is where a remote window keeps
    /// its own controls.
    controls_hovered: bool,
    /// Whether the pointer is over the bar or its handle, which is drawn above the
    /// picture and occludes it.
    ///
    /// The bar has to block the pointer so a press on a control does not also
    /// reach the remote screen, and an occluding layer is the one place the body
    /// stops being hovered: the pointer moving onto the bar would take the bar
    /// away in the same frame it arrived. Tracking the bar's own hover and
    /// OR-ing it with the body's is what keeps it under the pointer while the
    /// pointer is on it - including the folded handle, which is drawn only while
    /// one of the two says the pointer is here.
    bar_hovered: bool,
    /// Whether the floating toolbar is currently visible over the picture.
    ///
    /// Revealed briefly when the first frame arrives, on top-center pointer
    /// approach, or via Alt+Shift+T, and automatically removed from the element
    /// tree after [CONTROLS_AUTO_HIDE_DELAY] when not hovered (R2).
    controls_visible: bool,
    /// Whether the bar over the picture is folded away on purpose.
    ///
    /// The fold is the pane's own memory: another frame, a redraw and a step of the
    /// session keep it, and it is never written down - a new attempt starts with the
    /// bar shown, because the fold was a decision about this screen.
    controls_collapsed: bool,
    /// Whether the special keys dropdown menu is currently open in the floating toolbar.
    special_keys_open: bool,
    /// The toolbar control the keyboard cursor is on, while input belongs to the
    /// bar instead of the remote desktop (R2). `None` hands every key to the
    /// remote side again.
    toolbar_cursor: Option<ToolbarControl>,
    /// Monotonic debounce token for the toolbar auto-hide timer (R2).
    controls_idle_token: u64,
    /// Active chunked "Type clipboard as keystrokes" transfer, if running (R7).
    type_clipboard: Option<TypeClipboardState>,
    /// Monotonic cancellation token for chunked clipboard typing (R7).
    type_clipboard_token: u64,
    /// How many frames drew the bar over the picture, for the test that a folded bar
    /// is not drawn at all. The test window keeps the debug bounds of elements that
    /// are gone, so a frame count is the only honest way to say "not drawn".
    #[cfg(test)]
    controls_frames: u32,
    /// How many times this pane was asked to start, for the tests that prove one
    /// connection is one attempt. A guard keeps a second start from dialling, and
    /// the count says whether one was even asked for.
    #[cfg(test)]
    starts: usize,
    /// Why the last send failed, when it did, shown once beside the surface.
    send_problem: Option<String>,
    polling: bool,
    watching_focus: bool,
    /// Whether the window was the active one at the last draw, so the release on
    /// losing activation happens once instead of on every frame of an inactive
    /// window.
    was_active: bool,
    #[cfg(all(target_os = "macos", not(test)))]
    hotkey_capture: Option<mac_hotkeys::Capture>,
    /// Cached desktop tiles in row-major order. A frame replaces its dirty tiles.
    images: Rc<Vec<Option<Arc<RenderImage>>>>,
    image_size: (u32, u32),
    locale: Locale,
    /// The parts of the clipboard content last offered to the remote side or written
    /// here from it, so the same content is not offered again (R1-R3).
    shared: Vec<u64>,
    /// The clipboard's number at the pane's last read of it, so an unchanged
    /// clipboard is not read again (see [clipboard_generation]).
    read_generation: Option<u64>,
    /// Defer automatic clipboard work until the first live picture has been drawn,
    /// including for a pane that keeps focus during a reconnect.
    initial_clipboard: InitialClipboard,
    /// Enabled only for RDP startup timing diagnostics.
    picture_trace: Option<(std::time::Instant, bool)>,
    /// The notices on screen, with their sentences, in the order they arrived.
    notices: Vec<(DesktopNotice, String)>,
    /// Every notice this session has shown, so each is shown once.
    noticed: Vec<DesktopNotice>,
    /// Current remote desktop audio playback status (R8).
    audio_state: AudioState,
    /// Whether the user has muted remote desktop audio playback in this session (R8).
    audio_muted: bool,
    /// Whether the backend has confirmed an active audio stream (`AudioState::Playing`) in this session (R8).
    audio_playing: bool,
    /// The focus and activation observers, alive as long as the pane.
    subscriptions: Vec<Subscription>,
    /// The first control of the banner the window draws above an ended session, which
    /// Tab reaches from a pane that no longer sends keys (ADR-6, ADR-7). The window
    /// hands it in on every draw, and `None` when no banner is shown.
    banner_focus: std::cell::RefCell<Option<FocusHandle>>,
}

impl DesktopPane {
    pub(super) fn resume_identity(&self) -> super::home::ResumeIdentity {
        super::home::ResumeIdentity::desktop(&self.target)
    }

    /// The account actually submitted for this connection, including its domain.
    pub(super) fn connected_target(&self) -> String {
        self.resume_identity().target(self.locale)
    }

    /// A pane for a target that has not been started.
    pub fn new(
        target: DesktopTarget,
        locale: Locale,
        certificate_store: shellune_storage::TrustStore,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|pane: &mut Self, cx| {
            pane.close_link(cx);
            if let Some(image) = pane.pointer_image.take() {
                cx.drop_image(image, None);
            }
            for image in Rc::make_mut(&mut pane.images).drain(..).flatten() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let initial_audio = if target.audio() {
            AudioState::Pending
        } else {
            AudioState::Disabled
        };
        Self {
            availability: availability(target.protocol()),
            target,
            focus: cx.focus_handle(),
            link: None,
            surface: DesktopSurface::new(),
            pointer_shape: None,
            pointer_image: None,
            #[cfg(target_os = "macos")]
            native_cursor: None,
            pointer_dirty: false,
            #[cfg(test)]
            presented_cursor: CursorStyle::Arrow,
            input: InputQueue::new(),
            marked: None,
            pending_unicode_ascii: false,
            phase: DesktopPhase::NotStarted,
            stage: DesktopStage::NotStarted,
            connection_wait: None,
            wait_seconds: None,
            failed_stage: None,
            zoom: DesktopZoom::Fit,
            pan: (0.0, 0.0),
            fullscreen: false,
            viewport: None,
            asked_size: FIRST_DESKTOP_SIZE,
            asked_scale: 100,
            pending_dial: None,
            proxy_secret: None,
            last_sent: None,
            wheel_remainder: [0.0; 2],
            certificate: None,
            certificate_store,
            previous_pin: None,
            remember_certificate: false,
            pin_error: None,
            sign_in: None,
            provided_password: false,
            certificate_remember_focus: cx.focus_handle(),
            certificate_reject_focus: cx.focus_handle(),
            certificate_trust_focus: cx.focus_handle(),
            layer_reason: None,
            #[cfg(test)]
            started_password: None,
            #[cfg(test)]
            starts: 0,
            // A shot of a session is a shot of its controls too, and the capture runs
            // with no pointer over the picture: there the bar starts shown.
            controls_hovered: cfg!(feature = "ui-capture"),
            bar_hovered: false,
            controls_visible: cfg!(feature = "ui-capture"),
            controls_collapsed: false,
            special_keys_open: false,
            toolbar_cursor: None,
            controls_idle_token: 0,
            type_clipboard: None,
            type_clipboard_token: 0,
            #[cfg(test)]
            controls_frames: 0,
            send_problem: None,
            polling: false,
            watching_focus: false,
            was_active: false,
            #[cfg(all(target_os = "macos", not(test)))]
            hotkey_capture: None,
            images: Rc::default(),
            image_size: (0, 0),
            locale,
            shared: Vec::new(),
            read_generation: None,
            initial_clipboard: InitialClipboard::WaitingForPicture,
            picture_trace: None,
            notices: Vec::new(),
            noticed: Vec::new(),
            audio_state: initial_audio,
            audio_muted: false,
            audio_playing: false,
            subscriptions: Vec::new(),
            banner_focus: std::cell::RefCell::new(None),
        }
    }

    /// Hands the pane the first control of the banner the window draws above it for
    /// the next draw, or `None` when no banner is shown (ADR-6).
    pub fn set_banner_focus(&self, focus: Option<FocusHandle>) {
        *self.banner_focus.borrow_mut() = focus;
    }

    /// A pane already holding a link, which is how the tests drive every rule the
    /// window has without a server, and how the capture photographs the chrome of a
    /// session no server on this machine can produce.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn with_link(
        target: DesktopTarget,
        link: Box<dyn DesktopLink>,
        locale: Locale,
        certificate_store: shellune_storage::TrustStore,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::new(target, locale, certificate_store, cx);
        pane.link = Some(link);
        pane.phase = DesktopPhase::Connecting;
        pane.connection_wait = Some(crate::app::ConnectionWait::new());
        pane.stage = DesktopStage::Connecting;
        pane
    }

    /// Where the pane is.
    #[must_use]
    pub fn phase(&self) -> &DesktopPhase {
        &self.phase
    }

    /// The step of the connection the pane is on (R19).
    #[must_use]
    pub fn stage(&self) -> DesktopStage {
        self.stage
    }

    /// The step the session stopped on, when it ended after it started.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn failed_stage(&self) -> Option<DesktopStage> {
        self.failed_stage
    }

    /// How the picture is scaled into the pane (R18).
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn zoom(&self) -> DesktopZoom {
        self.zoom
    }

    /// How far a zoomed picture is panned.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn pan(&self) -> (f32, f32) {
        self.pan
    }

    /// Whether this pane asked the window to fill the screen (R18).
    #[must_use]
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// Takes the pane into the whole window, or gives it back (R18).
    ///
    /// The connection is not touched: only the window is asked for the screen and
    /// the pane keeps its link, its canvas and its place in the tab. Going back is
    /// the same call, which is what makes the round trip exact.
    pub fn set_fullscreen(
        &mut self,
        fullscreen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.fullscreen == fullscreen {
            return;
        }
        self.fullscreen = fullscreen;
        // The window's own full screen is what hides the task bar and the window
        // frame; the pane's flag is what hides this application's head above it.
        if window.is_fullscreen() != fullscreen {
            window.toggle_fullscreen();
        }
        // The next layout supplies the fullscreen dimensions to the live link.
        cx.notify();
    }

    /// Enters or leaves the whole window.
    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_fullscreen(!self.fullscreen, window, cx);
    }

    /// One step larger, for the zoom control and its shortcut (R18).
    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        let next = self.zoom.zoomed_in();
        if next != self.zoom {
            self.zoom = next;
            self.pan = (0.0, 0.0);
            self.repair_toolbar_cursor(cx);
            cx.notify();
        }
    }

    /// One step smaller, back to fitting the window at the bottom of the ladder.
    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let next = self.zoom.zoomed_out();
        if next != self.zoom {
            self.zoom = next;
            self.pan = (0.0, 0.0);
            self.repair_toolbar_cursor(cx);
            cx.notify();
        }
    }

    /// Folds the controls over the picture away, or brings them back (R2).
    ///
    /// When collapsed or auto-hidden, the bar is completely removed from the
    /// element tree so it leaves zero hitboxes over the remote desktop. The
    /// user can bring it back by moving the pointer into the top-center reveal
    /// band or pressing Alt+Shift+T.
    pub fn set_controls_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if collapsed {
            let changed = !self.controls_collapsed
                || self.controls_visible
                || self.bar_hovered
                || self.special_keys_open
                || self.toolbar_cursor.is_some();
            self.controls_collapsed = true;
            self.controls_visible = false;
            self.bar_hovered = false;
            self.special_keys_open = false;
            self.toolbar_cursor = None;
            self.controls_idle_token = self.controls_idle_token.wrapping_add(1);
            if changed {
                cx.notify();
            }
        } else {
            self.reveal_controls(cx);
        }
    }

    /// Reveals the floating toolbar and schedules its automatic dismissal when
    /// the pointer is not hovering over it (R2).
    pub fn reveal_controls(&mut self, cx: &mut Context<Self>) {
        let changed = self.controls_collapsed || !self.controls_visible;
        self.controls_collapsed = false;
        self.controls_visible = true;
        self.schedule_controls_auto_hide(cx);
        if changed {
            cx.notify();
        }
    }

    /// Toggles the floating toolbar without sending any input to the remote desktop (R2).
    ///
    /// The stroke is also the keyboard's way onto the bar: revealing the bar hands
    /// it the input, so a keyboard-only user reaches every control the pointer
    /// sees. Pressed while the cursor is on the bar it hands input back to the
    /// remote desktop; pressed with the bar shown but no cursor it folds the bar
    /// away, as it always has.
    pub fn toggle_controls(&mut self, cx: &mut Context<Self>) {
        if self.toolbar_cursor.is_some() {
            self.toolbar_cursor = None;
            cx.notify();
        } else if self.controls_shown() {
            self.set_controls_collapsed(true, cx);
        } else {
            self.reveal_controls(cx);
            self.enter_toolbar_cursor(cx);
        }
    }

    /// Whether a toolbar control can be activated right now. A zoom step at its
    /// end is disabled, so the cursor never lands on it and a click does nothing.
    fn toolbar_control_enabled(&self, control: ToolbarControl) -> bool {
        match control {
            ToolbarControl::ZoomOut => self.zoom.zoomed_out() != self.zoom,
            ToolbarControl::ZoomIn => self.zoom.zoomed_in() != self.zoom,
            ToolbarControl::AudioMute => self.audio_toggle_interactive(),
            _ => true,
        }
    }

    /// Current remote desktop audio status (R8).
    #[cfg(test)]
    #[must_use]
    pub fn audio_state(&self) -> &AudioState {
        &self.audio_state
    }

    /// Whether remote desktop audio playback is currently muted (R8).
    #[cfg(test)]
    #[must_use]
    pub fn is_audio_muted(&self) -> bool {
        self.audio_muted || matches!(self.audio_state, AudioState::Muted)
    }

    /// Whether the toolbar audio button can toggle mute right now.
    fn audio_toggle_interactive(&self) -> bool {
        self.target.audio()
            && matches!(
                self.audio_state,
                AudioState::Pending | AudioState::Playing | AudioState::Muted
            )
    }

    /// Mutes or unmutes remote desktop audio playback for the active session (R8).
    pub fn toggle_audio_mute(&mut self, cx: &mut Context<Self>) {
        if !self.audio_toggle_interactive() {
            return;
        }
        let next = !self.audio_muted;
        if let Some(link) = self.link.as_ref()
            && link.set_audio_muted(next).is_err()
        {
            return;
        }
        self.audio_muted = next;
        self.audio_state = if next {
            AudioState::Muted
        } else if self.audio_playing {
            AudioState::Playing
        } else {
            AudioState::Pending
        };
        cx.notify();
    }

    /// The enabled toolbar controls, in their left-to-right order.
    fn enabled_toolbar_controls(&self) -> Vec<ToolbarControl> {
        ToolbarControl::ORDER
            .into_iter()
            .filter(|control| self.toolbar_control_enabled(*control))
            .collect()
    }

    /// Puts the keyboard cursor on the first enabled control of the bar, keeping
    /// the bar drawn while the cursor owns the input (R2).
    fn enter_toolbar_cursor(&mut self, cx: &mut Context<Self>) {
        let enabled = self.enabled_toolbar_controls();
        if enabled.is_empty() {
            return;
        }
        self.toolbar_cursor = Some(enabled[0]);
        // The cursor is keyboard attention, so the bar must not vanish under it:
        // it counts the way the pointer's hover does.
        self.controls_idle_token = self.controls_idle_token.wrapping_add(1);
        cx.notify();
    }

    /// Moves the keyboard cursor across the enabled controls: `delta` steps along
    /// the bar, clamped at its ends; `None` is Home or End instead.
    fn move_toolbar_cursor(&mut self, delta: i32, cx: &mut Context<Self>) {
        let enabled = self.enabled_toolbar_controls();
        let Some(cursor) = self.toolbar_cursor else {
            return;
        };
        if enabled.is_empty() {
            return;
        }
        let next = match enabled.iter().position(|control| *control == cursor) {
            Some(position) => {
                let last = enabled.len().saturating_sub(1) as i32;
                enabled[(position as i32 + delta).clamp(0, last) as usize]
            }
            // A control that lost its enabled state since the cursor landed on it -
            // a zoom step that reached its end - holds no place, so the move lands
            // on the nearest enabled control in the move's direction rather than
            // skipping past it from the bar's first control.
            None => {
                let order = |control: ToolbarControl| {
                    ToolbarControl::ORDER
                        .iter()
                        .position(|candidate| *candidate == control)
                        .unwrap_or(0)
                };
                let at = order(cursor);
                if delta >= 0 {
                    enabled
                        .iter()
                        .copied()
                        .find(|control| order(*control) > at)
                        .unwrap_or(enabled[enabled.len() - 1])
                } else {
                    enabled
                        .iter()
                        .copied()
                        .rev()
                        .find(|control| order(*control) < at)
                        .unwrap_or(enabled[0])
                }
            }
        };
        if next != cursor {
            self.toolbar_cursor = Some(next);
            cx.notify();
        }
    }

    /// Keeps the keyboard cursor on a control that can be activated: a zoom step
    /// that reaches its end disables the control under the cursor, so the cursor
    /// walks on to the next enabled control down the bar - or back to the nearest
    /// one behind it at the bar's end - instead of resting on a dead control (R2).
    fn repair_toolbar_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(cursor) = self.toolbar_cursor else {
            return;
        };
        if self.toolbar_control_enabled(cursor) {
            return;
        }
        let enabled = self.enabled_toolbar_controls();
        let at = ToolbarControl::ORDER
            .iter()
            .position(|control| *control == cursor)
            .unwrap_or(0);
        let next = ToolbarControl::ORDER
            .iter()
            .skip(at + 1)
            .find(|control| enabled.contains(control))
            .or_else(|| {
                ToolbarControl::ORDER
                    .iter()
                    .take(at)
                    .rev()
                    .find(|control| enabled.contains(control))
            });
        match next {
            Some(control) if *control != cursor => {
                self.toolbar_cursor = Some(*control);
                cx.notify();
            }
            None => {
                self.toolbar_cursor = None;
                cx.notify();
            }
            _ => {}
        }
    }

    /// Jumps the keyboard cursor to the first or last enabled control.
    fn toolbar_cursor_to_end(&mut self, last: bool, cx: &mut Context<Self>) {
        let enabled = self.enabled_toolbar_controls();
        let target = if last {
            enabled.last()
        } else {
            enabled.first()
        };
        if let Some(target) = target
            && self.toolbar_cursor != Some(*target)
        {
            self.toolbar_cursor = Some(*target);
            cx.notify();
        }
    }

    /// The selector of the control the keyboard cursor is on, for the tests and
    /// the capture's arrival check. A selector rather than the control itself:
    /// the tests already speak in selectors, and the bar's own module stays
    /// private.
    #[cfg(any(test, feature = "ui-capture"))]
    #[must_use]
    pub fn toolbar_cursor_selector_for_test(&self) -> Option<&'static str> {
        self.toolbar_cursor.map(ToolbarControl::selector)
    }

    /// Reveals the bar and hands its keyboard cursor the input, for the capture
    /// scenarios, which cannot simulate the keystroke that does it.
    #[cfg(feature = "ui-capture")]
    pub fn reveal_toolbar_cursor(&mut self, cx: &mut Context<Self>) {
        self.reveal_controls(cx);
        self.enter_toolbar_cursor(cx);
    }

    /// Steps the toolbar keyboard cursor one control to the right, for the capture
    /// scenarios, which cannot simulate the keystroke that does it.
    #[cfg(feature = "ui-capture")]
    pub fn advance_toolbar_cursor_for_capture(&mut self, cx: &mut Context<Self>) {
        self.move_toolbar_cursor(1, cx);
    }

    /// The one action behind a toolbar control, shared by the click handler and
    /// the keyboard cursor so either side activates it exactly the same way.
    fn activate_toolbar_control(
        &mut self,
        control: ToolbarControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match control {
            ToolbarControl::ZoomOut => self.zoom_out(cx),
            ToolbarControl::ZoomToggle => self.zoom_toggle(cx),
            ToolbarControl::ZoomIn => self.zoom_in(cx),
            ToolbarControl::SpecialKeys => {
                self.special_keys_open = !self.special_keys_open;
                if self.special_keys_open {
                    self.controls_idle_token = self.controls_idle_token.wrapping_add(1);
                }
                cx.notify();
            }
            ToolbarControl::Screenshot => self.capture_screenshot(cx),
            ToolbarControl::ScreenshotSave => self.save_screenshot_png(cx),
            ToolbarControl::TypeClipboard => self.start_type_clipboard(cx),
            ToolbarControl::AudioMute => self.toggle_audio_mute(cx),
            ToolbarControl::Reconnect => {
                self.special_keys_open = false;
                cx.emit(DesktopPaneRequest::Reconnect);
            }
            ToolbarControl::Fullscreen => self.toggle_fullscreen(window, cx),
            ToolbarControl::Collapse => {
                self.set_controls_collapsed(true, cx);
            }
        }
    }

    fn schedule_controls_auto_hide(&mut self, cx: &mut Context<Self>) {
        if cfg!(feature = "ui-capture") {
            return;
        }
        self.controls_idle_token = self.controls_idle_token.wrapping_add(1);
        let token = self.controls_idle_token;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(CONTROLS_AUTO_HIDE_DELAY)
                .await;
            let _ = this.update(cx, |pane, cx| {
                pane.auto_hide_controls_if_idle(token, cx);
            });
        })
        .detach();
    }

    fn auto_hide_controls_if_idle(&mut self, token: u64, cx: &mut Context<Self>) {
        if self.controls_idle_token != token
            || self.bar_hovered
            || self.special_keys_open
            || self.toolbar_cursor.is_some()
            || !self.controls_visible
        {
            return;
        }
        self.controls_visible = false;
        cx.notify();
    }

    /// Forces the pending toolbar auto-hide timer to fire immediately, for tests.
    #[cfg(test)]
    pub fn trigger_controls_auto_hide_for_test(&mut self, cx: &mut Context<Self>) {
        let token = self.controls_idle_token;
        self.auto_hide_controls_if_idle(token, cx);
    }

    /// How many frames drew the bar over the picture, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn controls_frames_for_test(&self) -> u32 {
        self.controls_frames
    }

    /// Whether the bar over the picture is folded away, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn controls_collapsed_for_test(&self) -> bool {
        self.controls_collapsed
    }

    /// Fit and 100% are the two steps the readout names, so pressing it moves
    /// between them and the +/- buttons keep their own ladder.
    ///
    /// A zoom out of the way (50% or 75%) goes back to Fit rather than to 100%: the
    /// readout says what the picture is now, and the next press is the other end.
    pub fn zoom_toggle(&mut self, cx: &mut Context<Self>) {
        let next = if self.zoom.is_fit() {
            DesktopZoom::Percent(100)
        } else {
            DesktopZoom::Fit
        };
        if next != self.zoom {
            self.zoom = next;
            self.pan = (0.0, 0.0);
            self.repair_toolbar_cursor(cx);
            cx.notify();
        }
    }

    /// Back to the whole desktop in the space it has.
    pub fn zoom_fit(&mut self, cx: &mut Context<Self>) {
        if !self.zoom.is_fit() || self.pan != (0.0, 0.0) {
            self.zoom = DesktopZoom::Fit;
            self.pan = (0.0, 0.0);
            self.repair_toolbar_cursor(cx);
            cx.notify();
        }
    }

    /// Clamps `self.pan` in place against the current viewport and zoomed picture size (R4).
    fn clamp_current_pan(&mut self) {
        let Some(viewport) = self.viewport else {
            return;
        };
        let Some(percent) = self.zoom.percent() else {
            return;
        };
        let (width, height) = self.surface.size();
        if width == 0 || height == 0 {
            return;
        }
        let factor = f32::from(percent) / 100.0;
        self.pan = clamp_pan(
            viewport,
            (width as f32 * factor, height as f32 * factor),
            self.pan,
        );
    }

    /// Moves a zoomed picture by one scroll step, keeping it over the pane.
    fn pan_by(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if self.zoom.is_fit() {
            return;
        }
        let Some(viewport) = self.viewport else {
            return;
        };
        let (width, height) = self.surface.size();
        let factor = f32::from(self.zoom.percent().unwrap_or(100)) / 100.0;
        let next = clamp_pan(
            viewport,
            (width as f32 * factor, height as f32 * factor),
            (self.pan.0 + dx, self.pan.1 + dy),
        );
        if next != self.pan {
            self.pan = next;
            cx.notify();
        }
    }

    /// The frame buffer, for the tests and the capture probe.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn surface(&self) -> &DesktopSurface {
        &self.surface
    }

    /// The focus handle the window gives the picture.
    #[must_use]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// The reason the protocol layer itself gave for the last end, when it said
    /// anything.
    ///
    /// Kept beside the projection rather than inside it: the session record states
    /// the fact (a refused credential, a lost connection), and this is the layer's
    /// own sentence, which the status card shows under it.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn layer_reason(&self) -> Option<&str> {
        self.layer_reason
            .as_deref()
            .filter(|reason| !reason.trim().is_empty())
    }

    /// What the last [`Self::start`] was handed to sign in with, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn started_password(&self) -> Option<Option<&str>> {
        self.started_password
            .as_ref()
            .map(|password| password.as_deref())
    }

    /// Supply the transport for the inline prompt's next sign-in without
    /// dialing the network. The prompt still updates the account normally.
    #[cfg(test)]
    pub(crate) fn sign_in_link_for_test(&mut self, link: Box<dyn DesktopLink>) {
        assert!(self.link.is_none() && self.sign_in.is_some());
        self.link = Some(link);
    }

    /// Starts the session: dials it and takes the first frames.
    ///
    /// A protocol this build cannot speak ends the session with the reason instead
    /// of leaving a pane that looks like it is connecting.
    pub fn start(&mut self, password: Option<&str>, cx: &mut Context<Self>) {
        // Recorded before the link check: a pane a test mounted on a scripted link is
        // started the way the window starts one, and says what it was handed.
        #[cfg(test)]
        {
            self.starts += 1;
            self.started_password = Some(password.map(str::to_owned));
        }
        if self.link.is_some() {
            return;
        }
        if self.availability.is_built() {
            self.phase = DesktopPhase::Connecting;
            self.stage = DesktopStage::Connecting;
            self.connection_wait = Some(crate::app::ConnectionWait::new());
            self.input = InputQueue::new();
            self.last_sent = None;
            self.wheel_remainder = [0.0; 2];
            self.provided_password = password.is_some_and(|p| !p.is_empty());
            self.pending_dial = Some(password.map(shellune_core::SecretString::new));
            if self.viewport.is_some() {
                self.dial_pending(cx);
            } else {
                // Usually the first layout starts the dial with the exact pixel size.
                // A background tab may have no layout until it is selected.
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(120))
                        .await;
                    let _ = this.update(cx, |pane, cx| pane.dial_pending(cx));
                })
                .detach();
                cx.notify();
            }
            return;
        }
        // A build without the backend is not a connection that failed: another
        // attempt cannot start a library that was not compiled, so the session says
        // so and stops offering one.
        self.phase = DesktopPhase::Ended(SessionFailure::ReconnectUnavailable {
            reason: format!(
                "this build cannot open {}: {}",
                self.protocol_label(),
                self.availability.report()
            ),
        });
        cx.notify();
    }

    fn dial_pending(&mut self, cx: &mut Context<Self>) {
        let Some(password) = self.pending_dial.take() else {
            return;
        };
        let (width, height) = self.asked_size;
        let pin = match self.certificate_store.desktop_certificate(
            self.protocol_label(),
            self.target.address(),
            self.target.port(),
        ) {
            Ok(pin) => pin,
            Err(error) => {
                self.fail(LinkFailure::Io, &error.to_string(), cx);
                return;
            }
        };
        self.previous_pin = pin;
        let allowed_pin =
            if self.target.certificate() == shellune_core::RdpCertificatePolicy::Reject {
                None
            } else {
                self.previous_pin.as_deref()
            };
        self.picture_trace = (self.target.protocol() == shellune_core::ProtocolKind::Rdp
            && std::env::var_os("SHELLUNE_RDP_TRACE").is_some())
        .then(|| (std::time::Instant::now(), false));
        match NativeLink::open(
            &self.target,
            password.as_ref().map(|p| p.expose()),
            self.proxy_secret.clone(),
            allowed_pin,
            self.asked_scale,
            width,
            height,
        ) {
            Ok(link) => self.attach(Box::new(link), cx),
            Err(error) => self.fail(LinkFailure::Connect, &error.reason(), cx),
        }
    }

    fn protocol_label(&self) -> &'static str {
        match self.target.protocol() {
            shellune_core::ProtocolKind::Rdp => "RDP",
            shellune_core::ProtocolKind::Vnc => "VNC",
            _ => "a remote desktop",
        }
    }

    fn attach(&mut self, mut link: Box<dyn DesktopLink>, cx: &mut Context<Self>) {
        if let Err(error) = link.connect() {
            self.fail(LinkFailure::Connect, &error.reason(), cx);
            return;
        }
        self.link = Some(link);
        self.phase = DesktopPhase::Connecting;
        self.stage = DesktopStage::Connecting;
        self.connection_wait
            .get_or_insert_with(crate::app::ConnectionWait::new);
        self.failed_stage = None;
        // Preserve any previously drawn surface/images across a manual reconnect so
        // the last picture stays visible until the new session delivers its first
        // frame and atomically replaces it (R5).
        self.input = InputQueue::new();
        self.type_clipboard_token = self.type_clipboard_token.wrapping_add(1);
        self.type_clipboard = None;
        self.marked = None;
        self.pending_unicode_ascii = false;
        self.last_sent = None;
        self.wheel_remainder = [0.0; 2];
        self.send_problem = None;
        self.controls_collapsed = false;
        self.bar_hovered = false;
        self.set_pointer(None);
        self.wait_seconds = None;
        // A new session has said nothing yet and has not seen this clipboard.
        self.shared.clear();
        self.read_generation = None;
        self.initial_clipboard = InitialClipboard::WaitingForPicture;
        self.notices.clear();
        self.noticed.clear();
        self.audio_muted = false;
        self.audio_playing = false;
        self.audio_state = if self.target.audio() {
            AudioState::Pending
        } else {
            AudioState::Disabled
        };
        self.start_polling(cx);
        cx.notify();
    }

    /// Hands over the proxy password the next dial signs in to the proxy with (R5).
    pub fn set_proxy_secret(&mut self, secret: Option<shellune_core::SecretString>) {
        self.proxy_secret = secret;
    }

    /// The reason of a failure of a proxied connection, led by the side that failed
    /// (R5), or `None` when the reason stays as it is.
    fn proxied_reason(&self, failure: LinkFailure, reason: &str) -> Option<String> {
        self.target.proxy()?;
        // Without a link nothing was dialled yet: the reason is the window's own.
        let proxy_failure = self.link.as_ref()?.proxy_failure();
        proxied_failure_reason(self.locale, failure, reason, proxy_failure)
    }

    /// Ends the session with a reason, and stops polling.
    fn fail(&mut self, failure: LinkFailure, reason: &str, cx: &mut Context<Self>) {
        let proxied = self.proxied_reason(failure, reason);
        let reason = proxied.as_deref().unwrap_or(reason);
        if !reason.trim().is_empty() {
            self.layer_reason = Some(reason.to_owned());
        }
        let target = self.target.target();
        let was_live = matches!(self.phase, DesktopPhase::Live);
        // The step it stopped on is part of the reason: "signing in" and "showing
        // the desktop" are different problems, and the card says which one it was.
        if !was_live && !matches!(self.stage, DesktopStage::NotStarted) {
            self.failed_stage = Some(self.stage);
        }
        self.certificate = None;
        self.set_pointer(None);
        // Release any held keys/buttons while the link is still live, then drop any
        // unsent queued input so nothing stale can leak into a later reconnect (R5).
        if was_live {
            self.release_input();
        }
        self.phase = DesktopPhase::Ended(failure.session_failure(
            reason,
            self.target.protocol(),
            &target,
            was_live,
        ));
        self.type_clipboard_token = self.type_clipboard_token.wrapping_add(1);
        self.type_clipboard = None;
        self.input = InputQueue::new();
        self.marked = None;
        self.pending_unicode_ascii = false;
        self.last_sent = None;
        self.wheel_remainder = [0.0; 2];
        self.connection_wait = None;
        self.polling = false;
        self.close_link(cx);
        cx.notify();
    }

    fn close_link(&mut self, cx: &gpui::App) {
        self.pending_dial = None;
        self.sign_in = None;
        if let Some(mut link) = self.link.take() {
            // Wake pending network I/O now. A DNS lookup or TCP connect may still
            // have to finish before the backend can join its worker.
            link.shutdown();
            cx.background_executor()
                .spawn(async move { drop(link) })
                .detach();
        }
    }

    /// Stops the session and releases what it owns. Safe to call twice.
    pub fn stop(&mut self, cx: &gpui::App) {
        self.type_clipboard_token = self.type_clipboard_token.wrapping_add(1);
        self.type_clipboard = None;
        self.release_input();
        self.flush_input();
        self.close_link(cx);
        self.polling = false;
        if !matches!(self.phase, DesktopPhase::Ended(_)) {
            self.phase = DesktopPhase::Ended(SessionFailure::ConnectionLost);
        }
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DESKTOP_POLL_INTERVAL).await;
                let keep_going = this.update(cx, |pane, cx| pane.drain(cx));
                match keep_going {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Whether the surface is showing a live picture.
    pub fn is_live(&self) -> bool {
        matches!(self.phase, DesktopPhase::Live)
    }

    fn reconnecting(&self) -> bool {
        self.phase == DesktopPhase::Connecting && !self.surface.is_empty()
    }

    fn set_pointer(&mut self, shape: Option<PointerShape>) {
        if self.pointer_shape == shape {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.native_cursor = None;
        }
        self.pointer_shape = shape;
        self.pointer_dirty = true;
    }

    fn update_pointer_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.pointer_dirty) {
            return;
        }
        if let Some(old) = self.pointer_image.take() {
            cx.drop_image(old, Some(window));
        }
        let shape = match &self.pointer_shape {
            Some(PointerShape::Default)
                if self.target.protocol() == shellune_core::ProtocolKind::Rdp =>
            {
                Some(windows_arrow())
            }
            other => other.as_ref(),
        };
        if let Some(PointerShape::Bitmap {
            width,
            height,
            pixels,
            ..
        }) = shape
        {
            self.pointer_image = Some(Arc::new(RenderImage::from_bgra(
                gpui::size(
                    gpui::DevicePixels(i32::from(*width)),
                    gpui::DevicePixels(i32::from(*height)),
                ),
                pixels.clone(),
            )));
        }
    }

    /// A native precision cursor remains visible until there is a bitmap to paint.
    fn fallback_cursor(&self) -> CursorStyle {
        match (&self.pointer_shape, self.is_live(), self.target.protocol()) {
            (Some(PointerShape::Hidden), true, _) => CursorStyle::None,
            (None, true, shellune_core::ProtocolKind::Vnc) => CursorStyle::Crosshair,
            _ => CursorStyle::Arrow,
        }
    }

    /// Cancels an in-flight connection attempt.
    pub fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        if self.phase != DesktopPhase::Connecting {
            return;
        }
        self.fail(LinkFailure::Cancelled, "", cx);
    }

    /// Sends a special key combination (e.g. Ctrl+Alt+Del) to the remote desktop.
    pub fn send_special_key(&mut self, combo: SpecialKeyCombo, cx: &mut Context<Self>) {
        self.special_keys_open = false;
        if !self.can_send_input() {
            cx.notify();
            return;
        }
        self.input.push_combo(combo.keys());
        self.flush_input();
        cx.notify();
    }

    fn encode_screenshot_png(&self) -> Option<Vec<u8>> {
        let (width, height) = self.surface.size();
        if width == 0 || height == 0 {
            return None;
        }
        let mut pixels = self.surface.pixels();
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk.swap(0, 2);
        }
        image::RgbaImage::from_raw(width, height, pixels).and_then(|rgba| {
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(rgba)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .ok()
                .map(|()| png)
        })
    }

    /// Captures the current remote framebuffer as a PNG image on the system clipboard.
    pub fn capture_screenshot(&mut self, cx: &mut Context<Self>) {
        self.special_keys_open = false;
        let strings = self.locale.strings();
        match self.encode_screenshot_png() {
            Some(png) => {
                let image = gpui::Image::from_bytes(ImageFormat::Png, png);
                cx.write_to_clipboard(ClipboardItem::new_image(&image));
                cx.emit(DesktopPaneRequest::Toast {
                    tone: Tone::Positive,
                    title: strings.desktop_screenshot_copied.to_owned(),
                });
            }
            None => {
                cx.emit(DesktopPaneRequest::Toast {
                    tone: Tone::Danger,
                    title: strings.desktop_screenshot_failed.to_owned(),
                });
            }
        }
        cx.notify();
    }

    /// Captures the current remote framebuffer and prompts to save it as a PNG file (R7).
    pub fn save_screenshot_png(&mut self, cx: &mut Context<Self>) {
        self.special_keys_open = false;
        let strings = self.locale.strings();
        let Some(png) = self.encode_screenshot_png() else {
            cx.emit(DesktopPaneRequest::Toast {
                tone: Tone::Danger,
                title: strings.desktop_screenshot_failed.to_owned(),
            });
            cx.notify();
            return;
        };
        let slug: String = self
            .target
            .name()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '-'
                }
            })
            .take(48)
            .collect();
        let stem = slug.trim_matches('-');
        let file_name = format!(
            "{}-screenshot.png",
            if stem.is_empty() { "desktop" } else { stem }
        );
        let directory = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let answer = cx.prompt_for_new_path(&directory, Some(&file_name));
        cx.spawn(async move |this, cx| {
            let chosen = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            if let Some(path) = chosen {
                let write_result = std::fs::write(&path, &png);
                let _ = this.update(cx, |pane, cx| {
                    let strings = pane.locale.strings();
                    match write_result {
                        Ok(()) => cx.emit(DesktopPaneRequest::Toast {
                            tone: Tone::Positive,
                            title: strings.desktop_screenshot_saved.to_owned(),
                        }),
                        Err(_) => cx.emit(DesktopPaneRequest::Toast {
                            tone: Tone::Danger,
                            title: strings.desktop_screenshot_failed.to_owned(),
                        }),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Reads the local clipboard and streams its text as remote keystrokes in chunks (R7).
    ///
    /// Normalizes CRLF/CR to LF, skips unsupported control characters, caps payloads safely,
    /// surfaces a live Cancel pill while active, and halts immediately on Cancel or Disconnect.
    pub fn start_type_clipboard(&mut self, cx: &mut Context<Self>) {
        self.special_keys_open = false;
        if !self.can_send_input() {
            cx.notify();
            return;
        }
        let strings = self.locale.strings();
        let raw = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        let plan = match prepare_clipboard_type_text(&raw) {
            Ok(plan) => plan,
            Err(ClipboardTypeError::Empty) => {
                cx.emit(DesktopPaneRequest::Toast {
                    tone: Tone::Info,
                    title: strings.desktop_type_clipboard_empty.to_owned(),
                });
                cx.notify();
                return;
            }
        };
        if plan.truncated || plan.skipped_control > 0 {
            cx.emit(DesktopPaneRequest::Toast {
                tone: Tone::Warning,
                title: strings.desktop_type_clipboard_truncated.to_owned(),
            });
        }
        self.type_clipboard_token = self.type_clipboard_token.wrapping_add(1);
        let token = self.type_clipboard_token;
        self.type_clipboard = Some(TypeClipboardState {
            chars: plan.chars,
            offset: 0,
            token,
        });
        self.step_type_clipboard(token, cx);
    }

    /// Streams the next chunk of an active clipboard-typing run and schedules the next tick.
    fn step_type_clipboard(&mut self, token: u64, cx: &mut Context<Self>) {
        if self.type_clipboard_token != token || !self.can_send_input() {
            self.type_clipboard = None;
            cx.notify();
            return;
        }
        let Some(state) = self.type_clipboard.as_mut() else {
            return;
        };
        if state.token != token {
            return;
        }
        let end = (state.offset + TYPE_CLIPBOARD_CHUNK_CHARS).min(state.chars.len());
        let chunk: String = state.chars[state.offset..end].iter().collect();
        state.offset = end;
        let done = state.offset >= state.chars.len();
        if done {
            self.type_clipboard = None;
        }
        if !chunk.is_empty() {
            self.input.push_unicode_text(chunk);
            self.flush_input();
        }
        cx.notify();
        if !done {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(TYPE_CLIPBOARD_INTERVAL)
                    .await;
                let _ = this.update(cx, |pane, cx| {
                    pane.step_type_clipboard(token, cx);
                });
            })
            .detach();
        }
    }

    /// Cancels an active "Type clipboard as keystrokes" run immediately (R7).
    pub fn cancel_type_clipboard(&mut self, notify_toast: bool, cx: &mut Context<Self>) {
        self.type_clipboard_token = self.type_clipboard_token.wrapping_add(1);
        let was_active = self.type_clipboard.take().is_some();
        if was_active && notify_toast {
            cx.emit(DesktopPaneRequest::Toast {
                tone: Tone::Info,
                title: self
                    .locale
                    .strings()
                    .desktop_type_clipboard_cancelled
                    .to_owned(),
            });
        }
        cx.notify();
    }

    /// Whether a chunked clipboard-typing run is currently streaming, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn is_typing_clipboard_for_test(&self) -> bool {
        self.type_clipboard.is_some()
    }

    /// Whether the controls over the picture are currently mounted in the element tree (R2).
    pub(crate) fn controls_shown(&self) -> bool {
        !self.controls_collapsed
            && (self.controls_visible || self.bar_hovered || self.special_keys_open)
    }

    /// Whether the bar is drawn, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn controls_shown_for_test(&self) -> bool {
        self.controls_shown()
    }

    /// Records the pointer arriving on or leaving the bar itself.
    ///
    /// Hovering the bar pauses its auto-hide countdown; leaving it starts a fresh
    /// countdown so the bar gets out of the way once the user resumes remote work.
    pub(crate) fn set_bar_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.bar_hovered != hovered {
            self.bar_hovered = hovered;
            if hovered {
                self.controls_idle_token = self.controls_idle_token.wrapping_add(1);
            } else if self.controls_visible && !self.controls_collapsed {
                self.schedule_controls_auto_hide(cx);
            }
            cx.notify();
        }
    }

    /// Applies whatever the link has waiting, for a test or a capture.
    ///
    /// The polling task waits on the window's timer, which a test cannot advance and a
    /// capture has no frame to spend on, so both drive the same call directly -
    /// exactly as the terminal pane does.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn pump_once(&mut self, cx: &mut Context<Self>) -> bool {
        self.drain(cx)
    }

    /// Applies everything the link reported since the last poll.
    ///
    /// Every event is applied in the order it arrived: the regions of a frame that
    /// is still being decoded are copied into the canvas one after another and are
    /// never dropped in favour of a newer one. What is coalesced is the window's
    /// work - one notification and one picture per batch - because a snapshot that
    /// is half applied is not something the window should draw.
    ///
    /// Returns whether polling should continue.
    pub fn drain(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(link) = self.link.as_mut() else {
            return false;
        };
        let events = link.drain();
        // Input is flushed before the batch is applied so a key pressed during the
        // last interval reaches the peer in the same order the user produced it.
        let had_problem = self.send_problem.is_some();
        if !events.iter().any(|event| {
            matches!(
                event,
                LinkEvent::State {
                    state: LinkState::Connecting,
                    ..
                }
            )
        }) {
            self.flush_input();
        }
        if self.phase == DesktopPhase::Connecting
            && let Some(elapsed) = self.connection_wait.as_ref().map(|since| since.elapsed())
            && elapsed >= crate::app::CONNECT_STATE_FLOOR
            && self.wait_seconds != Some(elapsed.as_secs())
        {
            self.wait_seconds = Some(elapsed.as_secs());
            cx.notify();
        }
        if events.is_empty() && had_problem != self.send_problem.is_some() {
            cx.notify();
        }
        if events.is_empty() {
            return self.phase.wants_poll() || matches!(self.phase, DesktopPhase::NotStarted);
        }
        let mut keep = true;
        let mut redraw = had_problem != self.send_problem.is_some();
        for event in events {
            redraw |= match &event {
                LinkEvent::Frame(_) => !self.is_live(),
                LinkEvent::Pointer(shape) => self.pointer_shape.as_ref() != Some(shape),
                _ => true,
            };
            keep = self.apply(event, cx) && keep;
        }
        if redraw || self.surface.has_dirty_tiles() {
            cx.notify();
        }
        keep
    }

    fn apply(&mut self, event: LinkEvent, cx: &mut Context<Self>) -> bool {
        match event {
            LinkEvent::Pointer(shape) => {
                self.set_pointer(Some(shape));
                true
            }
            LinkEvent::FrameResize { size, retained } => {
                if self.is_live() {
                    self.surface.resize(size, retained);
                    if !self.zoom.is_fit() {
                        self.clamp_current_pan();
                    }
                }
                true
            }
            LinkEvent::Frame(region) => {
                let previous_size = self.surface.size();
                if self.reconnecting() {
                    let mut next = DesktopSurface::new();
                    if !next.apply(&region) {
                        return true;
                    }
                    self.surface = next;
                } else if !self.surface.apply(&region) {
                    // A region that does not fit its own desktop is refused rather
                    // than written past the canvas; the session keeps running.
                    return true;
                }
                if self.surface.size() != previous_size && !self.zoom.is_fit() {
                    self.clamp_current_pan();
                }
                if let Some((_, content @ false)) = &mut self.picture_trace {
                    *content = region
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| p[0] | p[1] | p[2] != 0);
                }
                if self.phase == DesktopPhase::Connecting {
                    // The first complete region means the session is showing a
                    // picture: that is the moment it is live, not the state event.
                    self.phase = DesktopPhase::Live;
                    self.stage = DesktopStage::Establishing;
                    self.connection_wait = None;
                    if !self.controls_collapsed {
                        self.reveal_controls(cx);
                    }
                }
                true
            }
            LinkEvent::State {
                state,
                failure,
                reason,
                ..
            } => self.apply_state(state, failure, &reason, cx),
            LinkEvent::Certificate {
                request_id,
                host,
                subject,
                issuer,
                fingerprint,
                ..
            } => {
                let question = CertificateQuestion {
                    request_id,
                    host,
                    subject,
                    issuer,
                    fingerprint,
                };
                if matches!(
                    self.target.certificate(),
                    shellune_core::RdpCertificatePolicy::Reject
                ) {
                    // The connection said it does not accept an untrusted
                    // certificate: the answer is no, before anything is drawn, and
                    // the reason the session ends is the certificate. The answer
                    // carries the request id from this very event - there is no
                    // question on screen to take it from - so the server is told
                    // at once instead of waiting for a decision that never comes,
                    // and the link is shut down rather than held open behind a
                    // session that already ended.
                    self.stage = DesktopStage::VerifyingCertificate;
                    let answer = self
                        .link
                        .as_ref()
                        .map(|link| link.answer_certificate(request_id, false));
                    match answer {
                        Some(Ok(())) => {}
                        // A link that cannot take the answer is not left running:
                        // the shutdown in fail() releases it either way.
                        Some(Err(error)) => self.layer_reason = Some(error.reason()),
                        None => {}
                    }
                    self.fail(LinkFailure::CertificateRejected, "", cx);
                    return false;
                }
                self.release_input();
                self.remember_certificate = false;
                self.pin_error = None;
                self.certificate = Some(question);
                self.stage = DesktopStage::VerifyingCertificate;
                cx.notify();
                true
            }
            LinkEvent::Clipboard { entries } => {
                self.receive_clipboard(&entries, cx);
                true
            }
            LinkEvent::Notice(notice) => {
                self.note(notice);
                cx.notify();
                true
            }
            LinkEvent::AudioState(state) => {
                match &state {
                    AudioState::Playing => {
                        self.audio_playing = true;
                        self.audio_muted = false;
                        self.audio_state = state;
                    }
                    AudioState::Muted => {
                        self.audio_muted = true;
                        self.audio_state = state;
                    }
                    AudioState::Pending => {
                        self.audio_playing = false;
                        if !self.audio_muted {
                            self.audio_state = state;
                        }
                    }
                    AudioState::Disabled
                    | AudioState::UnsupportedByServer
                    | AudioState::DeviceUnavailable(_) => {
                        self.audio_playing = false;
                        self.audio_muted = false;
                        self.audio_state = state;
                    }
                }
                self.repair_toolbar_cursor(cx);
                cx.notify();
                true
            }
        }
    }

    // ------------------------------------------------------------ clipboard

    /// Writes what the remote side copied to this computer's clipboard (R1-R3).
    ///
    /// The peer's clipboard becomes this computer's, which is the direction a user
    /// expects to be automatic. Text and image arrive together as one item. What was
    /// written is remembered as shared, so focusing the pane afterwards does not offer
    /// the same content straight back.
    fn receive_clipboard(&mut self, entries: &[ClipboardEntry], cx: &mut Context<Self>) {
        if !self.target.clipboard() {
            return;
        }
        let Some(item) = desktop_clipboard::local_item(entries) else {
            return;
        };
        self.shared = desktop_clipboard::prints(&item);
        let before = cx.clipboard_generation();
        cx.write_to_clipboard(item);
        // What is on the clipboard now is what was just shared; reading it back
        // would only find that out again. The write reports no failure, so only a
        // number that moved proves it landed: a clipboard another program held open
        // keeps its old content, which must still be read and offered later.
        let after = cx.clipboard_generation();
        if after != before {
            self.read_generation = after;
        }
    }

    /// Offers this computer's clipboard to the remote side, unless it is what was
    /// last offered or last received (R1-R4). Returns whether an offer was queued.
    ///
    /// Called when the pane takes the keyboard, when the window becomes active again
    /// with the pane focused, when the session goes live with the pane focused, and
    /// on the paste shortcut, so a remote program pastes what this computer holds
    /// whether it pastes by key or from its own menu.
    ///
    /// Nothing is read from the clipboard while sharing is off or the session is not
    /// live: a session still connecting - or waiting on a certificate answer - cannot
    /// take an offer, and one queued then would only come back as a send failure on
    /// the card the user is waiting on. Going live offers it instead.
    fn share_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.target.clipboard()
            || self.link.is_none()
            || !matches!(self.phase, DesktopPhase::Live)
        {
            return false;
        }
        self.initial_clipboard = InitialClipboard::Ready;
        let generation = cx.clipboard_generation();
        if generation.is_some() && generation == self.read_generation {
            return false;
        }
        // The number is kept only once the read succeeded: a clipboard another
        // program holds open reads as nothing, and remembering its number then would
        // skip that content for good instead of reading it on the next try.
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        self.read_generation = generation;
        let prints = desktop_clipboard::prints(&item);
        if prints.is_empty() || desktop_clipboard::already_shared(&prints, &self.shared) {
            return false;
        }
        let offer = desktop_clipboard::local_offer(&item, self.target.protocol());
        self.shared = prints;
        if offer.image_too_large {
            self.note(Notice::ClipboardTooLarge(ClipboardKind::Dib));
        }
        if offer.entries.is_empty() {
            return false;
        }
        self.input.push_clipboard(offer.entries);
        true
    }

    /// Shows a notice the first time this session reports it.
    ///
    /// The clipboard becoming ready withdraws the refusal said before it: the server
    /// was still signing in, and the sentence no longer holds.
    fn note(&mut self, notice: Notice) {
        if notice == Notice::ClipboardReady {
            self.notices
                .retain(|(kind, _)| *kind != DesktopNotice::ClipboardRefused);
            return;
        }
        let Some(kind) = DesktopNotice::of(notice) else {
            return;
        };
        if self.noticed.contains(&kind) {
            return;
        }
        self.noticed.push(kind);
        let text = notice_text(notice, self.locale.strings());
        self.notices.push((kind, text));
    }

    /// Puts the notices away and returns keyboard focus to the desktop surface (R5).
    /// Each still counts as shown for this session.
    pub fn dismiss_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.send_problem.is_some() || !self.notices.is_empty() {
            self.send_problem = None;
            self.notices.clear();
            cx.notify();
        }
        window.focus(&self.focus);
    }

    fn apply_state(
        &mut self,
        state: LinkState,
        failure: LinkFailure,
        reason: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        match state {
            LinkState::Idle | LinkState::Connecting => {
                self.set_pointer(None);
                if self.is_live() {
                    self.asked_size = (0, 0);
                    self.initial_clipboard = InitialClipboard::WaitingForPicture;
                    self.input = InputQueue::new();
                    self.last_sent = None;
                    self.wheel_remainder = [0.0; 2];
                    self.send_problem = None;
                    self.stage = DesktopStage::Connecting;
                    self.connection_wait = Some(crate::app::ConnectionWait::new());
                    self.wait_seconds = None;
                }
                self.phase = DesktopPhase::Connecting;
                true
            }
            LinkState::Connected => {
                // The protocol accepted the session. A picture may still be on its
                // way, which is a step of its own and the last one before the
                // session is live: the desktop is being built. The pane is not live
                // yet - a session with nothing drawn is not something a user can
                // use, and the record it feeds says the same - so this is a step
                // and not the end of connecting.
                if !matches!(self.phase, DesktopPhase::Live) {
                    self.stage = DesktopStage::Establishing;
                }
                true
            }
            LinkState::Closing | LinkState::Closed => {
                if !matches!(self.phase, DesktopPhase::Ended(_)) {
                    self.fail(LinkFailure::RemoteClosed, "", cx);
                }
                false
            }
            LinkState::Failed(reported) => {
                let failure = if reported == LinkFailure::None {
                    failure
                } else {
                    reported
                };
                if failure == LinkFailure::CredentialsRequired
                    || (failure == LinkFailure::Authentication
                        && self.provided_password
                        && !self.is_live())
                {
                    let rejected = (failure == LinkFailure::Authentication)
                        .then(|| crate::app::workspace::sanitize_diagnostic(reason));
                    self.close_link(cx);
                    self.polling = false;
                    self.certificate = None;
                    self.stage = DesktopStage::Authenticating;
                    self.phase = DesktopPhase::Connecting;
                    self.connection_wait = None;
                    let user =
                        (self.target.protocol() == shellune_core::ProtocolKind::Rdp).then(|| {
                            cx.new(|cx| {
                                let mut field = TextField::new("", cx);
                                field.set_text(self.target.user().unwrap_or_default(), cx);
                                field
                            })
                        });
                    let password = cx.new(|cx| {
                        let mut field = TextField::new("", cx);
                        field.set_masked(true, cx);
                        field.set_revealable(true, cx);
                        field
                    });
                    for field in user.iter().chain(std::iter::once(&password)) {
                        cx.observe(field, |_, _, cx| cx.notify()).detach();
                    }
                    self.sign_in = Some(SignIn {
                        cancel_focus: cx.focus_handle(),
                        connect_focus: cx.focus_handle(),
                        save_focus: cx.focus_handle(),
                        user,
                        password,
                        save: false,
                        focus_pending: true,
                        rejection: rejected,
                    });
                    cx.notify();
                    return false;
                }
                self.fail(failure, reason, cx);
                false
            }
        }
    }

    /// Whether the server's certificate question is waiting on screen, for a capture.
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn certificate_asked(&self) -> bool {
        self.certificate.is_some()
    }

    /// Answers the certificate question on screen.
    ///
    /// The link is answered before anything else happens, with the request id the
    /// question carries: a refusal that only stopped this pane would leave the
    /// server waiting out its own timeout with the worker and its socket still
    /// held. Accepting starts the sign-in, which is the next visible step; refusing
    /// ends the session, and ending it shuts the link down.
    pub fn answer_certificate(&mut self, accept: bool, cx: &mut Context<Self>) {
        if accept
            && self.remember_certificate
            && let Some(question) = &self.certificate
            && let Err(error) = self.certificate_store.remember_desktop_certificate(
                self.protocol_label(),
                self.target.address(),
                self.target.port(),
                &question.fingerprint,
            )
        {
            self.pin_error = Some(error.to_string());
            cx.notify();
            return;
        }
        let Some(question) = self.certificate.take() else {
            return;
        };
        let answer = self
            .link
            .as_ref()
            .map(|link| link.answer_certificate(question.request_id, accept));
        if let Some(Err(error)) = answer {
            self.layer_reason = Some(error.reason());
            if accept {
                // A certificate the server never hears accepted is a connection
                // that cannot go on, so the session ends with the layer's reason
                // instead of waiting for a picture that cannot arrive.
                self.fail(LinkFailure::CertificateRejected, &error.reason(), cx);
                return;
            }
            // A refusal that could not be delivered still ends the session; the
            // shutdown in fail() is what releases the connection.
        }
        if accept {
            self.stage = DesktopStage::Authenticating;
            cx.notify();
            return;
        }
        self.fail(LinkFailure::CertificateRejected, "", cx);
    }

    fn update_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = self.surface.size();
        if size != self.image_size {
            let old_columns = self.image_size.0.div_ceil(DESKTOP_TILE) as usize;
            let columns = size.0.div_ceil(DESKTOP_TILE) as usize;
            let images = Rc::make_mut(&mut self.images);
            let old_images = std::mem::take(images);
            images.resize_with(self.surface.tile_count(), || None);
            for (index, old) in old_images.into_iter().enumerate() {
                if let Some(old) = old {
                    let column = index % old_columns;
                    let new_index = (index / old_columns) * columns + column;
                    if column < columns && new_index < images.len() {
                        images[new_index] = Some(old);
                    } else {
                        cx.drop_image(old, Some(window));
                    }
                }
            }
            self.image_size = size;
        }
        let dirty: Vec<_> = self.surface.take_dirty_tiles().collect();
        if dirty.is_empty() {
            return;
        }
        let images = Rc::make_mut(&mut self.images);
        images.resize_with(self.surface.tile_count(), || None);
        for index in dirty {
            if let Some(old) = images[index].take() {
                cx.drop_image(old, Some(window));
            }
            images[index] = self.surface.tile(index).map(|(w, h, bytes)| {
                Arc::new(RenderImage::from_bgra(
                    gpui::size(gpui::DevicePixels(w as i32), gpui::DevicePixels(h as i32)),
                    bytes,
                ))
            });
        }
    }

    /// Lay out the desktop once. Moving the cursor reuses all cached tile images.
    fn picture_tiles(&self) -> impl IntoElement + 'static {
        let images = Rc::clone(&self.images);
        let size = self.image_size;
        gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let scale = window.scale_factor();
                let clip = window.content_mask().bounds;
                for (index, image) in images.iter().enumerate() {
                    let Some(image) = image else {
                        continue;
                    };
                    let tile = desktop_tile_bounds(bounds, size, index, scale);
                    if !tile.is_empty()
                        && tile.to_pixels(scale).intersects(&clip)
                        && let Err(error) = window.paint_image_tile(tile, Arc::clone(image))
                    {
                        eprintln!("could not paint desktop tile: {error}");
                    }
                }
            },
        )
        .absolute()
        .inset_0()
    }

    // ---------------------------------------------------------------- input

    /// Whether the pane may enqueue and forward remote input (R5).
    fn can_send_input(&self) -> bool {
        self.phase.accepts_input() && self.certificate.is_none() && self.sign_in.is_none()
    }

    fn flush_input(&mut self) {
        if !self.can_send_input() {
            return;
        }
        let Some(link) = self.link.as_ref() else {
            return;
        };
        match self.input.flush(link.as_ref()) {
            // Only a send that really carried something clears the warning: a
            // flush with nothing to send - the poll does one on every batch -
            // would otherwise wipe the sentence one frame after it was drawn, and
            // the user would never learn that their clipboard text went nowhere.
            Ok(sent) => {
                if sent > 0 {
                    self.send_problem = None;
                }
            }
            Err(error) => self.send_problem = Some(error.reason()),
        }
    }

    /// Puts the send warning on the surface, for a test or a capture.
    ///
    /// The real path sets it when a send the user asked for fails, and clears it only
    /// when a later send really carried something. This writes the same field so a
    /// shot of the strip is the strip the failure draws, not a copy of it.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn show_send_problem(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.send_problem = Some(reason.to_owned());
        cx.notify();
    }

    /// Why the last send failed, when the warning is up, for a test.
    #[cfg(test)]
    #[must_use]
    pub fn send_problem(&self) -> Option<&str> {
        self.send_problem.as_deref()
    }

    /// Releases everything the remote side may still think is held (R17).
    ///
    /// Called when the picture loses the keyboard, when the window is not the
    /// active one and when the session is closed. The releases go through the same
    /// queue as everything else, so the order the user produced is kept.
    pub fn release_input(&mut self) {
        #[cfg(all(target_os = "macos", not(test)))]
        {
            self.hotkey_capture = None;
        }
        if self.input.release_all() > 0 {
            self.flush_input();
        }
        self.marked = None;
        self.pending_unicode_ascii = false;
        self.last_sent = None;
        self.wheel_remainder = [0.0; 2];
    }

    /// The remote pixel under a window position, through the fit the picture is
    /// drawn with at the current zoom and pan.
    ///
    /// The same inverse serves a full screen and a zoomed picture: the viewport is
    /// measured from the last painted frame, so entering or leaving the full screen
    /// changes the numbers the pointer is mapped through and nothing else.
    fn remote_point(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        if !self.can_send_input() {
            return None;
        }
        to_remote_in(
            self.viewport?,
            self.surface.size(),
            self.zoom,
            self.pan,
            position,
        )
    }

    fn on_mouse_down(
        &mut self,
        button: MouseButton,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        // Clicking the picture is a statement that input belongs to the remote
        // desktop again, so the toolbar's keyboard cursor leaves with it.
        if self.toolbar_cursor.is_some() {
            self.toolbar_cursor = None;
        }
        let Some((x, y)) = self.remote_point(event.position) else {
            return;
        };
        let Some(bit) = pointer_button(button) else {
            return;
        };
        let buttons = self.input.held_buttons().with(bit);
        self.input.push_pointer(x, y, buttons);
        self.last_sent = Some((x, y));
        self.flush_input();
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        // Reveal a hidden/collapsed toolbar when the pointer approaches the
        // top-center edge without holding a mouse button (R2). Evaluated purely
        // from coordinates so the hidden state leaves zero hitboxes.
        if !self.images.is_empty()
            && !self.controls_shown()
            && !self.input.held_buttons().any_button()
            && self.certificate.is_none()
            && self.sign_in.is_none()
            && let Some(viewport) = self.viewport
            && in_controls_reveal_zone(viewport, event.position)
        {
            self.reveal_controls(cx);
        }
        // The overlay follows movement at display speed, including movement
        // inside one magnified desktop pixel. The cached desktop is reused.
        #[cfg(target_os = "macos")]
        let software_cursor = self.native_cursor.is_none();
        #[cfg(not(target_os = "macos"))]
        let software_cursor = true;
        if software_cursor && self.pointer_image.is_some() {
            cx.notify();
        }
        let Some((x, y)) = self.remote_point(event.position) else {
            return;
        };
        if self.last_sent != Some((x, y)) {
            self.input.push_pointer(x, y, self.input.held_buttons());
            self.last_sent = Some((x, y));
        }
        // Do not wait for the UI polling timer during a drag. The worker queue
        // coalesces consecutive moves without crossing a press or release.
        if self.input.held_buttons().any_button() {
            self.flush_input();
        }
    }

    fn on_mouse_up(&mut self, button: MouseButton, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if !self.can_send_input() {
            return;
        }
        let Some(bit) = pointer_button(button) else {
            return;
        };
        if !self.input.held_buttons().contains(bit) {
            return;
        }
        let buttons = self.input.held_buttons().without(bit);
        let position = self
            .remote_point(event.position)
            .or(self.last_sent)
            .unwrap_or((0, 0));
        self.input.push_pointer(position.0, position.1, buttons);
        self.flush_input();
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let (dx, dy) = match event.delta {
            ScrollDelta::Lines(delta) => (delta.x, delta.y),
            ScrollDelta::Pixels(delta) => (f32::from(delta.x) / 40.0, f32::from(delta.y) / 40.0),
        };
        let Some((x, y)) = self.remote_point(event.position) else {
            return;
        };
        cx.stop_propagation();
        if !self.zoom.is_fit() && event.modifiers.shift {
            self.wheel_remainder = [0.0; 2];
            self.pan_by(-dx * 40.0, -dy * 40.0, cx);
            return;
        }
        // GPUI deltas describe content movement. Negative Y reveals later rows
        // and negative X reveals columns to the right. Keep sub-notch motion
        // across short touchpad gestures, independently for each axis.
        let mut sent = false;
        for (remainder, (delta, positive, negative)) in self.wheel_remainder.iter_mut().zip([
            (dy, Buttons::WHEEL_UP, Buttons::WHEEL_DOWN),
            (dx, Buttons::WHEEL_LEFT, Buttons::WHEEL_RIGHT),
        ]) {
            if *remainder * delta < 0.0 {
                *remainder = 0.0;
            }
            let total = *remainder + delta;
            *remainder = total.fract();
            let steps = total.trunc().clamp(-10.0, 10.0) as i32;
            let button = if steps > 0 { positive } else { negative };
            for _ in 0..steps.unsigned_abs() {
                self.input.push_wheel(x, y, button);
                sent = true;
            }
        }
        if !sent {
            return;
        }
        self.last_sent = Some((x, y));
        self.flush_input();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.certificate.is_some() {
            if keystroke.key == "tab"
                && !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.platform
            {
                let mut stops = vec![
                    &self.certificate_reject_focus,
                    &self.certificate_trust_focus,
                ];
                if self
                    .certificate
                    .as_ref()
                    .is_some_and(|q| !q.fingerprint.is_empty())
                {
                    stops.push(&self.certificate_remember_focus);
                }
                let active = stops.iter().position(|f| f.is_focused(window));
                let next = if keystroke.modifiers.shift {
                    (active.unwrap_or(0) + stops.len() - 1) % stops.len()
                } else {
                    active.map_or(0, |n| (n + 1) % stops.len())
                };
                window.focus(stops[next]);
                cx.stop_propagation();
            } else if keystroke.key == "escape" && keystroke.modifiers == Modifiers::default() {
                window.focus(&self.focus);
                self.answer_certificate(false, cx);
                cx.stop_propagation();
            } else if matches!(keystroke.key.as_str(), "enter" | "space")
                && keystroke.modifiers == Modifiers::default()
            {
                cx.stop_propagation();
            }
            // The pending decision owns input. Local accelerators may still bubble.
            return;
        }

        // A session that ended sends no keys, so Tab moves on to the banner above the
        // pane and its commands are reached without the pointer, as from a terminal
        // (ADR-6). A live session keeps Tab: it is the remote side's key.
        let modifiers = &keystroke.modifiers;
        if keystroke.key == "tab"
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.shift
            && matches!(self.phase, DesktopPhase::Ended(_))
            && let Some(focus) = self.banner_focus.borrow().clone()
        {
            window.focus(&focus);
            cx.stop_propagation();
            return;
        }
        // While the toolbar's keyboard cursor owns the input, the plain navigation
        // and activation keys drive the bar and never reach the remote side: the
        // arrows and Home/End move across the enabled controls, Enter and Space
        // press the control the cursor is on, and Escape hands the input back to
        // the remote desktop (R2). The local accelerators below - F11, the Alt
        // zoom keys, Alt+Shift+T - keep working while the cursor is up, because
        // they are the window's own keys in either state.
        if self.toolbar_cursor.is_some() && keystroke.modifiers == Modifiers::default() {
            match keystroke.key.as_str() {
                "escape" => {
                    self.toolbar_cursor = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "left" => {
                    self.move_toolbar_cursor(-1, cx);
                    cx.stop_propagation();
                    return;
                }
                "right" => {
                    self.move_toolbar_cursor(1, cx);
                    cx.stop_propagation();
                    return;
                }
                "home" => {
                    self.toolbar_cursor_to_end(false, cx);
                    cx.stop_propagation();
                    return;
                }
                "end" => {
                    self.toolbar_cursor_to_end(true, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" | "space" => {
                    // A held key repeats the event, not the action: one press is one
                    // activation, the way one click is. A disabled control - a zoom
                    // step at its end - does not activate, the way its click does not.
                    if !event.is_held
                        && let Some(control) = self.toolbar_cursor
                        && self.toolbar_control_enabled(control)
                    {
                        self.activate_toolbar_control(control, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        // The pane hands every key to the remote side, so the local controls that
        // belong to the pane itself are taken here, before the key table can turn
        // them into remote keys: F11 for the whole window (R18), Alt with the
        // zoom keys (R18), and Alt+Shift+T to toggle the floating toolbar without
        // sending any side-effect key to the remote desktop (R2). Shift is the way
        // past F11 - Shift+F11 is the remote application's own F11.
        if !keystroke.modifiers.control && !keystroke.modifiers.platform {
            match keystroke.key.as_str() {
                "f11" if !keystroke.modifiers.alt && !keystroke.modifiers.shift => {
                    self.toggle_fullscreen(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "t" | "T" if keystroke.modifiers.alt && keystroke.modifiers.shift => {
                    self.toggle_controls(cx);
                    cx.stop_propagation();
                    return;
                }
                "+" | "=" if keystroke.modifiers.alt => {
                    self.zoom_in(cx);
                    cx.stop_propagation();
                    return;
                }
                "-" if keystroke.modifiers.alt => {
                    self.zoom_out(cx);
                    cx.stop_propagation();
                    return;
                }
                "0" if keystroke.modifiers.alt => {
                    self.zoom_fit(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if self.toolbar_cursor.is_some() {
            // The bar owns the keyboard while its cursor is on it: a key the local
            // accelerators above did not claim is swallowed here rather than typed
            // into the remote session the user is not looking at (R2).
            cx.stop_propagation();
            return;
        }
        if !self.can_send_input() {
            return;
        }
        if keystroke.modifiers.platform && !cfg!(target_os = "macos") {
            // The Windows or Super key is not forwarded (see remote_modifiers), so a
            // key pressed with it would reach the remote side as its bare letter -
            // Super+V would type a v. It is this computer's shortcut, not a key.
            return;
        }
        let paste = keystroke.key == "v"
            && shortcut_modifier_held(&keystroke.modifiers)
            && !keystroke.modifiers.alt;
        if paste {
            // Paste is this computer's clipboard going to the remote one first, and
            // then the shortcut itself, so the remote program really pastes (R4).
            // The offer is queued ahead of the keys and leaves in that order. With
            // sharing off, or nothing new to offer, the shortcut goes alone and the
            // remote program pastes what its own clipboard holds. A backend that
            // cannot carry the offer says so instead of dropping it silently.
            self.share_clipboard(cx);
        }
        // While an IME composition is active, or for any plain printable/dead
        // keystroke without command modifiers, leave propagation open so GPUI
        // forwards the event to the OS input method (`NSTextInputContext` on macOS,
        // `TranslateMessage` on Windows, or XIM/Wayland on Linux) and commits the
        // resulting text through `EntityInputHandler::replace_text_in_range`.
        if !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.function
            && (self.marked.is_some() || defers_to_input_handler(keystroke))
        {
            self.pending_unicode_ascii =
                self.marked.is_none() && keystroke_mismatches_us_layout(keystroke);
            return;
        }
        self.pending_unicode_ascii = false;
        let Some(codes) = key_codes(&keystroke.key) else {
            // A key this build does not translate is not sent as something else;
            // leaving propagation open lets the OS input handler commit if needed.
            return;
        };
        // The modifiers the user holds are held on the remote side around the key,
        // so a shortcut arrives as the shortcut and not as its bare letter.
        for (modifier, down) in remote_modifiers(&keystroke.modifiers) {
            self.input.set_modifier(modifier, down);
        }
        self.input.push_key(codes, true);
        self.flush_input();
        cx.stop_propagation();
        cx.notify();
    }

    /// Lets go on the remote side of a modifier the user let go of here.
    ///
    /// Only releases: a modifier pressed alone is not sent, because a press the
    /// remote side reads alone - Alt opens a menu bar - is not what pressing it for
    /// a shortcut of this window meant. It goes down with the next key instead.
    fn on_modifiers_changed(&mut self, event: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        if !self.can_send_input() {
            return;
        }
        let mut released = false;
        for (modifier, down) in remote_modifiers(&event.modifiers) {
            if !down {
                released |= self.input.set_modifier(modifier, false);
            }
        }
        if released {
            self.flush_input();
            cx.notify();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.certificate.is_some() {
            if event.keystroke.key == "escape" && event.keystroke.modifiers == Modifiers::default()
            {
                window.focus(&self.focus);
                self.answer_certificate(false, cx);
                cx.stop_propagation();
            }
            return;
        }
        if !self.can_send_input() {
            return;
        }
        let Some(codes) = key_codes(&event.keystroke.key) else {
            return;
        };
        if !self
            .input
            .held_keys()
            .iter()
            .any(|held| held.scancode == codes.scancode && held.extended == codes.extended)
        {
            return;
        }
        self.input.push_key(codes, false);
        self.flush_input();
        cx.stop_propagation();
        cx.notify();
    }

    // ---------------------------------------------------------------- drawing

    /// What the pane says it is doing, in the step it is on (R19).
    ///
    /// Every step of a connection the protocol reports has its own sentence, so a
    /// server that is waiting for a certificate decision and one that is deciding
    /// on a password do not look the same, and a failure names the step it
    /// stopped on instead of leaving the user to guess where it went wrong.
    fn status_card(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let strings = self.locale.strings();
        let (tone, headline, detail) = match &self.phase {
            DesktopPhase::NotStarted => (
                Tone::Neutral,
                format!("{} {}", self.protocol_label(), self.target.name()),
                self.availability.report().to_owned(),
            ),
            DesktopPhase::Connecting => (
                Tone::Neutral,
                if self.reconnecting() {
                    crate::app::copy::fill(
                        crate::app::copy::ux_for(self.locale).banner_reconnecting,
                        &[("target", &self.target.target())],
                    )
                } else {
                    self.stage.headline(strings).to_owned()
                },
                match self.wait_seconds {
                    Some(seconds) => format!(
                        "{}  ·  {} {}:{:02}",
                        self.target.target(),
                        strings.desktop_wait_time,
                        seconds / 60,
                        seconds % 60
                    ),
                    None => self.target.target(),
                },
            ),
            DesktopPhase::Live => (
                Tone::Positive,
                strings.desktop_live.to_owned(),
                encryption_note(&self.target).to_owned(),
            ),
            DesktopPhase::Ended(failure) => (
                Tone::Danger,
                strings.desktop_ended.to_owned(),
                crate::app::workspace::sanitize_diagnostic(&match (
                    self.failed_stage,
                    self.layer_reason(),
                ) {
                    // The step it stopped on, the fact the record states and the
                    // layer's own sentence, in that order.
                    (Some(stage), Some(reason)) => {
                        format!("{} - {} - {reason}", stage.headline(strings), failure)
                    }
                    (Some(stage), None) => format!("{} - {failure}", stage.headline(strings)),
                    (None, Some(reason)) => format!("{failure} - {reason}"),
                    (None, None) => failure.to_string(),
                }),
            ),
        };
        // The status card a terminal's place shows (ADR-7): the place the picture will
        // be is waiting, live or ended, and says so the way a session without a
        // terminal does. While the connection is being made the emblem is the loading
        // mark.
        let emblem = match self.phase {
            DesktopPhase::Connecting => components::loading_indicator(metrics),
            _ => icons::icon(Icon::Monitor, metrics.icon_size(), tone.text()).into_any_element(),
        };
        let mut card = components::status_card(
            tone,
            emblem,
            div()
                .debug_selector(|| "desktop.status.headline".to_owned())
                .child(SharedString::from(headline)),
            (!detail.is_empty()).then(|| {
                div()
                    .debug_selector(|| "desktop.status.detail".to_owned())
                    .child(SharedString::from(detail))
            }),
            metrics,
        )
        .debug_selector(|| "desktop.status".to_owned());
        let warnings = self
            .send_problem
            .iter()
            .chain(self.notices.iter().map(|(_, text)| text));
        // A warning is a line of the card in its tone, with the tone's mark, wrapping
        // inside the card.
        for problem in warnings {
            card = card.child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .h(metrics.label_size() * 1.4)
                            .child(components::status_mark(
                                Tone::Warning,
                                metrics.scale(spacing::NARROW),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .text_color(Tone::Warning.text())
                            .child(SharedString::from(problem.clone())),
                    ),
            );
        }
        // Connecting shows a Cancel button; an ended session shows a Reconnect button.
        match &self.phase {
            DesktopPhase::Connecting => {
                card = card.child(
                    div()
                        .flex()
                        .justify_end()
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(
                            components::compact_button(
                                strings.desktop_cancel_connect,
                                Variant::Secondary,
                                metrics,
                            )
                            .id(SharedString::from("desktop.status.cancel"))
                            .debug_selector(|| "desktop.status.cancel".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.cancel_connect(cx);
                                },
                            )),
                        ),
                );
            }
            DesktopPhase::Ended(_) => {
                card = card.child(
                    div()
                        .flex()
                        .justify_end()
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(
                            components::icon_label_button(
                                Icon::Refresh,
                                strings.desktop_reconnect,
                                Variant::Primary,
                                metrics,
                            )
                            .h(metrics.compact_control_height())
                            .px(metrics.scale(spacing::SNUG))
                            .id(SharedString::from("desktop.status.reconnect"))
                            .debug_selector(|| "desktop.status.reconnect".to_owned())
                            .on_click(cx.listener(
                                |_this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    cx.emit(DesktopPaneRequest::Reconnect);
                                },
                            )),
                        ),
                );
            }
            DesktopPhase::NotStarted | DesktopPhase::Live => {}
        }
        // Centred and capped by the shared rule, so it is measured at the width it is
        // painted at (ADR-2).
        components::status_card_slot(card, metrics).px(metrics.scale(spacing::LOOSE))
    }

    /// The strip that says a send did not reach the remote side (R18).
    ///
    /// It is a layer over the picture rather than a line in the status card,
    /// because the card is only drawn while there is no picture: the moment input
    /// starts failing is exactly the moment the session is live, and a sentence
    /// nobody can see is the same as swallowing the text. Nothing here is cleared
    /// by the next frame - only by a later send that really carried something -
    /// so a lost paste stays on screen long enough to be read.
    ///
    /// The session's notices (R1-R5) share the strip: a refused clipboard or a folder
    /// that was not mapped is said here once, under the send warning when there is
    /// one, and stays until it is dismissed.
    fn notice_strip(&self, metrics: Metrics, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if self.send_problem.is_none() && self.notices.is_empty() {
            return None;
        }
        let line = |text: &str| {
            div()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(SharedString::from(text.to_owned()))
        };
        let mut lines = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE));
        if let Some(problem) = &self.send_problem {
            lines = lines.child(line(problem));
        }
        for (kind, text) in &self.notices {
            let selector = kind.selector();
            lines = lines.child(line(text).debug_selector(move || selector.to_owned()));
        }
        let dismiss = (self.send_problem.is_some() || !self.notices.is_empty()).then(|| {
            components::compact_button(
                self.locale.strings().desktop_notice_dismiss,
                Variant::Ghost,
                metrics,
            )
            .flex_none()
            .id(SharedString::from("desktop.notice.dismiss"))
            .debug_selector(|| "desktop.notice.dismiss".to_owned())
            .on_click(cx.listener(|this, _event, window, cx| this.dismiss_notices(window, cx)))
        });
        // The warning banner, lifted onto the picture: it floats over a remote
        // screen whose colours are not ours, so it carries the floating layer's
        // shadow to stay apart from it (R6). It stands at the picture's foot, so the
        // zoom controls at its head stay whole in a narrow window (ADR-7).
        Some(cursor_over(
            components::banner(Tone::Warning, metrics)
                .absolute()
                .bottom_0()
                .left_0()
                .w(gpui::Length::Auto)
                .m(metrics.scale(spacing::TIGHT))
                .max_w(metrics.scale(NOTICE_WIDTH))
                .flex_row()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .elevation(theme::Elevation::Overlay)
                .occlude()
                .debug_selector(|| "desktop.notice".to_owned())
                // A press on the strip belongs to it: the picture underneath is not
                // clicked at the same time.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
                )
                .child(icons::icon(
                    Icon::Monitor,
                    metrics.small_icon_size(),
                    Tone::Warning.text(),
                ))
                .child(lines)
                .children(dismiss),
            // The strip is a notice of this window's, laid over the picture: it
            // keeps the arrow the picture hides.
            CursorStyle::Arrow,
        ))
    }

    /// The press every toolbar control shows while the pointer holds it down: the
    /// fill deepens a step and the bottom edge thickens inside the control's fixed
    /// frame, so the press is read from the control's shape - the same thickened
    /// edge the labelled buttons wear - and not from a tint alone. The frame is a
    /// fixed square or a fixed height, so the edge never moves a neighbour.
    fn toolbar_press_style(style: gpui::StyleRefinement) -> gpui::StyleRefinement {
        style
            .bg(theme::swatch(palette::SURFACE_PRESSED))
            .border_b_2()
            .border_color(theme::swatch(palette::BORDER_STRONG))
    }

    /// The keyboard cursor's ring around one toolbar control: always bordered so
    /// the control does not shift by a pixel when the cursor arrives, with only
    /// the cursor's own control wearing the focus colour (R2).
    fn toolbar_ring(&self, control: ToolbarControl, inner: gpui::Stateful<gpui::Div>) -> gpui::Div {
        let focused = self.toolbar_cursor == Some(control);
        let metrics = theme::metrics();
        div()
            .flex_none()
            .border_1()
            .rounded(metrics.radius_medium())
            .border_color(if focused {
                theme::swatch(palette::FOCUS_RING)
            } else {
                theme::clear()
            })
            .child(inner)
    }

    /// Live protocol/encryption/resolution status pill displayed on the connected floating bar (R7).
    fn status_badge(&self, metrics: Metrics, compact: bool) -> gpui::Stateful<gpui::Div> {
        let strings = self.locale.strings();
        let (proto, enc_label, encrypted) = match self.target.protocol() {
            shellune_core::ProtocolKind::Rdp => ("RDP", strings.desktop_enc_rdp, true),
            shellune_core::ProtocolKind::Vnc if self.target.requires_encryption() => {
                ("VNC", strings.desktop_enc_vnc_tls, true)
            }
            _ => ("VNC", strings.desktop_enc_vnc_plain, false),
        };
        let (w, h) = self.surface.size();
        let full_label = if w > 0 && h > 0 {
            format!("{proto} · {enc_label} · {w}×{h}")
        } else {
            format!("{proto} · {enc_label}")
        };
        let display_label = if compact {
            format!("{proto} · {enc_label}")
        } else {
            full_label.clone()
        };
        let zoom_desc = match self.zoom.percent() {
            Some(p) => format!("{p}%"),
            None => strings.desktop_zoom_fit.to_owned(),
        };
        let tip = format!(
            "{full_label} ({zoom_desc})\n{}",
            encryption_note(&self.target)
        );
        let (icon, tone_color) = if encrypted {
            (Icon::Lock, theme::swatch(palette::POSITIVE))
        } else {
            (Icon::AlertTriangle, theme::swatch(palette::WARNING))
        };
        div()
            .id(SharedString::from("desktop.status_badge"))
            .debug_selector(|| "desktop.status_badge".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .h(metrics.hit_target())
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_small())
            .bg(theme::swatch(palette::SURFACE))
            .border_1()
            .border_color(if encrypted {
                theme::swatch(palette::BORDER)
            } else {
                theme::swatch(palette::WARNING)
            })
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .tooltip(components::tooltip(tip))
            .child(icons::icon(icon, metrics.small_icon_size(), tone_color))
            .child(SharedString::from(display_label))
    }

    /// Compact RDP shared-drive indicator on the connected floating bar (R7).
    fn drive_badge(
        &self,
        metrics: Metrics,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if self.target.protocol() != shellune_core::ProtocolKind::Rdp {
            return None;
        }
        let folder = self.target.drive_folder()?.to_owned();
        let strings = self.locale.strings();
        let has_issue = self.notices.iter().any(|(kind, _)| {
            matches!(
                kind,
                DesktopNotice::DriveUnavailable | DesktopNotice::DriveRefused
            )
        });
        let tip = if has_issue {
            format!("{}: {folder}", strings.desktop_drive_badge_issue)
        } else {
            format!("{}: {folder}", strings.desktop_drive_badge_tip)
        };
        let folder_for_click = folder.clone();
        let button = if compact {
            components::icon_only_button(Icon::Folder, metrics).size(metrics.hit_target())
        } else {
            components::icon_label_button(
                Icon::Folder,
                strings.desktop_drive_badge,
                Variant::Ghost,
                metrics,
            )
            .h(metrics.hit_target())
        };
        Some(
            button
                .flex_none()
                .when(has_issue, |btn| {
                    btn.border_1().border_color(theme::swatch(palette::WARNING))
                })
                .id(SharedString::from("desktop.drive_badge"))
                .debug_selector(|| "desktop.drive_badge".to_owned())
                .tooltip(components::tooltip(tip))
                .on_click(cx.listener(move |_this, _event, _window, cx| {
                    cx.stop_propagation();
                    #[cfg(not(test))]
                    cx.reveal_path(std::path::Path::new(&folder_for_click));
                    #[cfg(test)]
                    let _ = &folder_for_click;
                })),
        )
    }

    /// Live cancel pill mounted while streaming clipboard text as remote keystrokes (R7).
    fn type_clipboard_pill(
        &self,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let state = self.type_clipboard.as_ref()?;
        let strings = self.locale.strings();
        let progress = format!(
            "{} ({}/{})",
            strings.desktop_typing_clipboard,
            state.offset,
            state.chars.len()
        );
        let mut pill = components::floating_bar(metrics)
            .id(SharedString::from("desktop.type_clipboard.pill"))
            .debug_selector(|| "desktop.type_clipboard.pill".to_owned())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .px(metrics.space(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(icons::icon(
                        Icon::Key,
                        metrics.small_icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(SharedString::from(progress)),
            )
            .child(
                components::compact_button(
                    strings.desktop_typing_cancel,
                    Variant::Secondary,
                    metrics,
                )
                .h(metrics.hit_target())
                .id(SharedString::from("desktop.type_clipboard.cancel"))
                .debug_selector(|| "desktop.type_clipboard.cancel".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.cancel_type_clipboard(true, cx);
                })),
            );
        pill.style().mouse_cursor = Some(CursorStyle::Arrow);
        Some(pill)
    }

    /// The controls the pane owns: the whole window and the zoom steps (R18).
    ///
    /// Docked top-center over the picture so it stays clear of a remote window's
    /// top-right close/maximize/minimize buttons and top-left menu bar. Each control
    /// carries a selector of its own so the window-level tests can press the same
    /// button the user does instead of calling the method behind it.
    fn controls(&self, metrics: Metrics, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        const COMPACT_BADGE_THRESHOLD: f32 = 820.0;
        let strings = self.locale.strings();
        let pane_width = self
            .viewport
            .map(|b| f32::from(b.size.width))
            .unwrap_or_else(|| f32::from(window.viewport_size().width));
        let compact_badges = pane_width < f32::from(metrics.scale(COMPACT_BADGE_THRESHOLD));
        let zoom = self.zoom.percent().map(|percent| format!("{percent}%"));
        let fullscreen = if self.fullscreen {
            strings.desktop_fullscreen_exit
        } else {
            strings.desktop_fullscreen_enter
        };
        // The keyboard cursor is a ring around the control it sits on: the ring is
        // always bordered so the control does not shift by a pixel when the cursor
        // arrives, and only the cursor's control wears the focus colour (R2).
        let ring = |control: ToolbarControl, inner: gpui::Stateful<gpui::Div>| -> gpui::Div {
            self.toolbar_ring(control, inner)
        };
        // The shared floating bar with the toolbar's compact buttons: the controls float
        // over a picture that is not ours, like a menu floats over the page (R6).
        // Mounted only while `controls_shown()` is true so hidden/collapsed states leave
        // zero hitboxes over the remote desktop (R2).
        let mut bar = components::floating_bar(metrics)
            .max_w_full()
            .min_w_0()
            .flex_wrap()
            .justify_center()
            .debug_selector(|| "desktop.controls".to_owned())
            .id(SharedString::from("desktop.controls.bar"))
            // The bar is above an occluding layer, so the body stops being hovered
            // when the pointer lands on it: the bar's own hover is what keeps it
            // drawn while a control is under the pointer.
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                this.set_bar_hovered(*hovered, cx);
            }))
            // A press on a control belongs to the control: the picture underneath
            // is not clicked at the same time.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
            )
            .child(self.status_badge(metrics, compact_badges))
            .children(self.drive_badge(metrics, compact_badges, cx))
            .child(components::divider_vertical(metrics).mx(metrics.space(spacing::HAIRLINE)))
            .child(ring(
                ToolbarControl::ZoomOut,
                components::icon_only_button(Icon::ZoomOut, metrics)
                    // A step at its end is dimmed and loses its hand and its click:
                    // the opacity is the shape of the state, not a colour hint.
                    .when(self.zoom.zoomed_out() == self.zoom, |button| {
                        button.opacity(0.45).cursor_default()
                    })
                    .id(SharedString::from("desktop.zoom.out"))
                    .debug_selector(|| "desktop.zoom.out".to_owned())
                    .tooltip(components::tooltip(format!(
                        "{} (Alt+-)",
                        strings.desktop_zoom_out
                    )))
                    .when(self.zoom.zoomed_out() != self.zoom, |button| {
                        button
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.activate_toolbar_control(ToolbarControl::ZoomOut, window, cx)
                            }))
                            .active(Self::toolbar_press_style)
                    }),
            ))
            // The readout is the switch between the two steps it names: pressing
            // "Fit" asks for 100% and pressing "100%" asks to fit the window again.
            // Fitting the window is drawn as its icon; a fixed zoom keeps its
            // number, because the number is the state and an icon could not say
            // which step.
            .child(ring(
                ToolbarControl::ZoomToggle,
                match zoom {
                    Some(percent) => components::compact_button(percent, Variant::Ghost, metrics)
                        .flex_none()
                        .min_w(metrics.scale(ZOOM_LABEL_WIDTH))
                        .justify_center(),
                    None => components::icon_only_button(Icon::Fit, metrics),
                }
                .id(SharedString::from("desktop.zoom.fit"))
                .debug_selector(|| "desktop.zoom.fit".to_owned())
                .tooltip(components::tooltip(if self.zoom.is_fit() {
                    // The icon alone does not say what it is: name the state, then
                    // the step a press takes.
                    format!("{} (Alt+0) → 100%", strings.desktop_zoom_fit)
                } else {
                    format!(
                        "{} (Alt+0) · {}",
                        strings.desktop_zoom_fit,
                        crate::app::copy::ux_for(self.locale).desktop_pan_hint
                    )
                }))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.activate_toolbar_control(ToolbarControl::ZoomToggle, window, cx)
                }))
                .active(Self::toolbar_press_style),
            ))
            .child(ring(
                ToolbarControl::ZoomIn,
                components::icon_only_button(Icon::ZoomIn, metrics)
                    .when(self.zoom.zoomed_in() == self.zoom, |button| {
                        button.opacity(0.45).cursor_default()
                    })
                    .id(SharedString::from("desktop.zoom.in"))
                    .debug_selector(|| "desktop.zoom.in".to_owned())
                    .tooltip(components::tooltip(format!(
                        "{} (Alt+=)",
                        strings.desktop_zoom_in
                    )))
                    .when(self.zoom.zoomed_in() != self.zoom, |button| {
                        button
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.activate_toolbar_control(ToolbarControl::ZoomIn, window, cx)
                            }))
                            .active(Self::toolbar_press_style)
                    }),
            ))
            .child(components::divider_vertical(metrics).mx(metrics.space(spacing::HAIRLINE)))
            .child(ring(
                ToolbarControl::SpecialKeys,
                components::toggle_icon_button(Icon::Key, self.special_keys_open, metrics)
                    // A switch that is on keeps the pressed edge the momentary press
                    // only borrows: the thickened bottom edge inside the fixed square
                    // is the held-down shape, so the state is read without colour.
                    .when(self.special_keys_open, |button| {
                        button
                            .border_b_2()
                            .border_color(theme::swatch(palette::ACCENT))
                    })
                    .id(SharedString::from("desktop.special_keys"))
                    .debug_selector(|| "desktop.special_keys".to_owned())
                    .tooltip(components::tooltip(format!(
                        "{} · {}",
                        strings.desktop_special_keys, strings.desktop_special_keys_hint
                    )))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.activate_toolbar_control(ToolbarControl::SpecialKeys, window, cx)
                    }))
                    .active(Self::toolbar_press_style),
            ))
            .child(ring(
                ToolbarControl::Screenshot,
                components::icon_only_button(Icon::Camera, metrics)
                    .id(SharedString::from("desktop.screenshot"))
                    .debug_selector(|| "desktop.screenshot".to_owned())
                    .tooltip(components::tooltip(strings.desktop_screenshot))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.activate_toolbar_control(ToolbarControl::Screenshot, window, cx)
                    }))
                    .active(Self::toolbar_press_style),
            ))
            .child(ring(
                ToolbarControl::ScreenshotSave,
                components::icon_only_button(Icon::Download, metrics)
                    .id(SharedString::from("desktop.screenshot.save"))
                    .debug_selector(|| "desktop.screenshot.save".to_owned())
                    .tooltip(components::tooltip(strings.desktop_screenshot_save))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.activate_toolbar_control(ToolbarControl::ScreenshotSave, window, cx)
                    }))
                    .active(Self::toolbar_press_style),
            ))
            .child(ring(
                ToolbarControl::TypeClipboard,
                components::toggle_icon_button(Icon::Copy, self.type_clipboard.is_some(), metrics)
                    .id(SharedString::from("desktop.type_clipboard"))
                    .debug_selector(|| "desktop.type_clipboard".to_owned())
                    .tooltip(components::tooltip(format!(
                        "{} · {}",
                        strings.desktop_type_clipboard, strings.desktop_type_clipboard_hint
                    )))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.activate_toolbar_control(ToolbarControl::TypeClipboard, window, cx)
                    }))
                    .active(Self::toolbar_press_style),
            ))
            .when(self.target.audio(), |bar| {
                let audio_ux = crate::app::copy::monitor_ux::monitor_ux_for(self.locale);
                let interactive = self.audio_toggle_interactive();
                let (label, tooltip, muted_or_warn) = match &self.audio_state {
                    AudioState::Playing => (
                        audio_ux.desktop_audio_playing,
                        audio_ux.desktop_audio_tooltip_playing.to_owned(),
                        false,
                    ),
                    AudioState::Muted => (
                        audio_ux.desktop_audio_muted,
                        audio_ux.desktop_audio_tooltip_muted.to_owned(),
                        true,
                    ),
                    AudioState::Pending | AudioState::Disabled => (
                        audio_ux.desktop_audio_pending,
                        audio_ux.desktop_audio_tooltip_pending.to_owned(),
                        false,
                    ),
                    AudioState::UnsupportedByServer => (
                        audio_ux.desktop_audio_unsupported,
                        audio_ux.desktop_audio_tooltip_unsupported.to_owned(),
                        true,
                    ),
                    AudioState::DeviceUnavailable(reason) => (
                        audio_ux.desktop_audio_no_device,
                        crate::app::copy::fill(
                            audio_ux.desktop_audio_tooltip_no_device,
                            &[("reason", reason.as_str())],
                        ),
                        true,
                    ),
                };
                bar.child(ring(
                    ToolbarControl::AudioMute,
                    components::compact_button(label, Variant::Ghost, metrics)
                        .flex_none()
                        .when(!interactive, |button| button.opacity(0.6).cursor_default())
                        .when(interactive && muted_or_warn, |button| {
                            button
                                .border_b_2()
                                .border_color(theme::swatch(palette::ACCENT))
                        })
                        .id(SharedString::from("desktop.audio"))
                        .debug_selector(|| "desktop.audio".to_owned())
                        .tooltip(components::tooltip(tooltip))
                        .when(interactive, |button| {
                            button
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.activate_toolbar_control(
                                        ToolbarControl::AudioMute,
                                        window,
                                        cx,
                                    )
                                }))
                                .active(Self::toolbar_press_style)
                        }),
                ))
            })
            .child(ring(
                ToolbarControl::Reconnect,
                components::icon_only_button(Icon::Refresh, metrics)
                    .id(SharedString::from("desktop.reconnect"))
                    .debug_selector(|| "desktop.reconnect".to_owned())
                    .tooltip(components::tooltip(strings.desktop_reconnect))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.activate_toolbar_control(ToolbarControl::Reconnect, window, cx)
                    }))
                    .active(Self::toolbar_press_style),
            ))
            .child(components::divider_vertical(metrics).mx(metrics.space(spacing::HAIRLINE)))
            .child(ring(
                ToolbarControl::Fullscreen,
                components::icon_only_button(
                    if self.fullscreen {
                        Icon::FullscreenExit
                    } else {
                        Icon::Zoom
                    },
                    metrics,
                )
                .id(SharedString::from("desktop.fullscreen"))
                .debug_selector(|| "desktop.fullscreen".to_owned())
                .tooltip(components::tooltip(format!("{fullscreen} (F11)")))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.activate_toolbar_control(ToolbarControl::Fullscreen, window, cx)
                }))
                .active(Self::toolbar_press_style),
            ))
            // Folding the bar away is the pane's own control, so a remote screen is
            // left alone once the person has said they do not want the bar over it.
            .child(components::divider_vertical(metrics).mx(metrics.space(spacing::HAIRLINE)))
            .child(ring(
                ToolbarControl::Collapse,
                components::icon_only_button(Icon::ChevronUp, metrics)
                    .id(SharedString::from("desktop.controls.collapse"))
                    .debug_selector(|| "desktop.controls.collapse".to_owned())
                    .tooltip(components::tooltip(strings.desktop_hide_controls))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.activate_toolbar_control(ToolbarControl::Collapse, window, cx)
                    }))
                    .active(Self::toolbar_press_style),
            ));
        // The bar is this window's control, not part of the picture: it shows the
        // ordinary arrow even while the picture underneath hides its pointer. The
        // buttons keep their own pointing hand, which is set on them and painted
        // after the bar.
        bar.style().mouse_cursor = Some(CursorStyle::Arrow);
        let mut stack = div()
            .flex()
            .flex_col()
            .items_center()
            .max_w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(bar);
        if let Some(pill) = self.type_clipboard_pill(metrics, cx) {
            stack = stack.child(pill);
        }
        if self.special_keys_open {
            const SPECIAL_KEYS_MENU_WIDTH: f32 = 212.0;
            let mut menu = components::menu_card("desktop.special_keys.menu", metrics)
                .w(metrics.scale(SPECIAL_KEYS_MENU_WIDTH))
                .id(SharedString::from("desktop.special_keys.menu"))
                .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                    this.set_bar_hovered(*hovered, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
                );
            for (selector, label, combo) in [
                (
                    "desktop.special_keys.ctrl_alt_del",
                    strings.desktop_key_ctrl_alt_del,
                    SpecialKeyCombo::CtrlAltDel,
                ),
                (
                    "desktop.special_keys.alt_tab",
                    strings.desktop_key_alt_tab,
                    SpecialKeyCombo::AltTab,
                ),
                (
                    "desktop.special_keys.alt_f4",
                    strings.desktop_key_alt_f4,
                    SpecialKeyCombo::AltF4,
                ),
                (
                    "desktop.special_keys.ctrl_shift_esc",
                    strings.desktop_key_ctrl_shift_esc,
                    SpecialKeyCombo::CtrlShiftEsc,
                ),
                (
                    "desktop.special_keys.lock_screen",
                    strings.desktop_key_lock_screen,
                    SpecialKeyCombo::LockScreen,
                ),
                (
                    "desktop.special_keys.win",
                    strings.desktop_key_win,
                    SpecialKeyCombo::Win,
                ),
                (
                    "desktop.special_keys.print_screen",
                    strings.desktop_key_print_screen,
                    SpecialKeyCombo::PrintScreen,
                ),
            ] {
                menu = menu.child(
                    components::compact_button(label, Variant::Ghost, metrics)
                        .w_full()
                        .min_h(metrics.hit_target())
                        .justify_start()
                        .id(SharedString::from(selector))
                        .debug_selector(move || selector.to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.send_special_key(combo, cx);
                        })),
                );
            }
            menu.style().mouse_cursor = Some(CursorStyle::Arrow);
            stack = stack.child(menu);
        }
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .px(metrics.space(spacing::TIGHT))
            .pt(metrics.space(spacing::TIGHT))
            .flex()
            .justify_center()
            .child(stack)
    }

    /// Low-interference top-center micro-handle shown while the floating toolbar is collapsed.
    fn controls_handle(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        const CONTROLS_HANDLE_WIDTH: f32 = 48.0;
        const CONTROLS_HANDLE_HEIGHT: f32 = 14.0;
        const CONTROLS_HANDLE_ICON_SIZE: f32 = 10.0;
        let strings = self.locale.strings();
        let mut pill = div()
            .id(SharedString::from("desktop.controls.handle"))
            .debug_selector(|| "desktop.controls.handle".to_owned())
            .flex()
            .items_center()
            .justify_center()
            .w(metrics.scale(CONTROLS_HANDLE_WIDTH))
            .h(metrics.scale(CONTROLS_HANDLE_HEIGHT))
            .rounded_b(metrics.radius_small())
            .bg(theme::faded(theme::swatch(palette::CHROME), 0.78))
            .border_b_1()
            .border_l_1()
            .border_r_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .cursor_pointer()
            .occlude()
            .tooltip(components::tooltip(format!(
                "{} (Alt+Shift+T)",
                strings.desktop_show_controls
            )))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.reveal_controls(cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| cx.stop_propagation()),
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                cx.stop_propagation();
                this.reveal_controls(cx);
            }))
            .child(icons::icon(
                Icon::ChevronDown,
                metrics.scale(CONTROLS_HANDLE_ICON_SIZE),
                theme::swatch(palette::TEXT_MUTED),
            ));
        pill.style().mouse_cursor = Some(CursorStyle::PointingHand);
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(pill)
    }

    fn submit_credentials(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = &self.sign_in else {
            return;
        };
        let mut updated_user = None;
        if let Some(user) = &fields.user {
            let name = user.read(cx).text().trim();
            if name.is_empty() {
                window.focus(user.read(cx).focus_handle());
                return;
            }
            self.target.set_user(name.to_owned());
            updated_user = Some(name.to_owned());
        }
        let password = shellune_core::SecretString::new(fields.password.read(cx).text());
        let save = fields.save;
        fields
            .password
            .update(cx, |field, cx| field.set_text("", cx));
        self.sign_in = None;
        window.focus(&self.focus);
        if save && !password.is_empty() {
            cx.emit(DesktopPaneRequest::SaveCredentials {
                user: updated_user,
                password: password.clone(),
            });
        }
        self.start(Some(password.expose()), cx);
    }

    fn sign_in_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let strings = self.locale.strings();
        let metrics = theme::metrics();
        let fields = self.sign_in.as_mut().expect("sign-in form is active");
        let password = fields.password.clone();
        let user = fields.user.clone();
        let save = fields.save;
        let save_focus = fields.save_focus.clone();
        if std::mem::take(&mut fields.focus_pending) {
            let field = user
                .as_ref()
                .filter(|f| f.read(cx).text().is_empty())
                .unwrap_or(&password);
            window.focus(field.read(cx).focus_handle());
        }
        // Empty passwords are allowed for servers configured without one.
        let ready = user
            .as_ref()
            .is_none_or(|u| !u.read(cx).text().trim().is_empty());
        let row = |label, field: gpui::Entity<TextField>, selector: &'static str| {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .w_full()
                .gap(metrics.scale(spacing::NARROW))
                .child(components::form_label(label, metrics))
                .child(
                    div()
                        .w_full()
                        .debug_selector(move || selector.to_owned())
                        .child(field),
                )
        };
        let cancel_focus = fields.cancel_focus.clone();
        let connect_focus = fields.connect_focus.clone();
        let mut stops: Vec<FocusHandle> = user
            .iter()
            .chain(std::iter::once(&password))
            .map(|field| field.read(cx).focus_handle().clone())
            .collect();
        stops.push(save_focus.clone());
        stops.push(cancel_focus.clone());
        if ready {
            stops.push(connect_focus.clone());
        }
        let connect = if ready {
            components::button(strings.remote_connect, Variant::Primary, metrics)
        } else {
            components::button_with_state(
                strings.remote_connect,
                Variant::Primary,
                components::ControlState::Disabled,
                metrics,
            )
        };
        let card = components::status_card(
            Tone::Info,
            icons::icon(Icon::Lock, metrics.icon_size(), Tone::Info.text()).into_any_element(),
            div().child(strings.desktop_credentials_title),
            Some(div().child(format!("{} · {}", self.target.name(), self.target.target()))),
            metrics,
        )
        .debug_selector(|| "desktop.signin.card".to_owned())
        .gap(metrics.scale(spacing::BASE))
        .children(fields.rejection.as_deref().map(|reason| {
            let sanitized = crate::app::workspace::sanitize_diagnostic(reason);
            div()
                .debug_selector(|| "desktop.signin.rejection".to_owned())
                .text_size(metrics.caption_size())
                .text_color(Tone::Danger.text())
                .child(sanitized)
        }))
        .children(
            user.clone()
                .map(|field| row(strings.host_field_user, field, "desktop.signin.user")),
        )
        .child(row(
            strings.auth_password,
            password.clone(),
            "desktop.signin.password",
        ))
        .child(
            components::checkbox(
                "desktop.signin.save",
                strings.desktop_save_credentials,
                save,
                metrics,
            )
            .debug_selector(|| "desktop.signin.save".to_owned())
            .track_focus(&save_focus)
            .focus(|style| {
                style
                    .border_1()
                    .border_color(theme::swatch(palette::FOCUS_RING))
            })
            .on_click(cx.listener(|pane, _, _, cx| {
                if let Some(fields) = pane.sign_in.as_mut() {
                    fields.save = !fields.save;
                    cx.notify();
                }
            })),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::button(strings.host_cancel, Variant::Secondary, metrics)
                        .id("desktop.signin.cancel")
                        .track_focus(&cancel_focus)
                        .focus(|s| {
                            s.border_2()
                                .border_color(theme::swatch(palette::FOCUS_RING))
                        })
                        .on_click(cx.listener(|pane, _, _, cx| {
                            pane.sign_in = None;
                            pane.fail(LinkFailure::Cancelled, "", cx);
                        })),
                )
                .child(
                    connect
                        .id("desktop.signin.connect")
                        .debug_selector(|| "desktop.signin.connect".to_owned())
                        .when(ready, |btn| {
                            btn.track_focus(&connect_focus)
                                .focus(|s| {
                                    s.border_2()
                                        .border_color(theme::swatch(palette::FOCUS_RING))
                                })
                                .on_click(cx.listener(|pane, _, window, cx| {
                                    pane.submit_credentials(window, cx)
                                }))
                        }),
                ),
        );
        div()
            .id("desktop.signin")
            .track_focus(&self.focus)
            .debug_selector(|| "desktop.signin".to_owned())
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .justify_center()
            .bg(theme::swatch(palette::CANVAS))
            .child(
                div()
                    .id("desktop.signin.scroll")
                    .w_full()
                    .min_h_0()
                    .max_h_full()
                    .overflow_y_scroll()
                    .p(metrics.scale(spacing::BASE))
                    .child(components::status_card_slot(card, metrics)),
            )
            .capture_key_down(cx.listener(move |pane, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "enter" | "space" if cancel_focus.is_focused(window) => {
                        pane.sign_in = None;
                        pane.fail(LinkFailure::Cancelled, "", cx);
                    }
                    "space" if save_focus.is_focused(window) => {
                        if let Some(fields) = pane.sign_in.as_mut() {
                            fields.save = !fields.save;
                            cx.notify();
                        }
                    }
                    "enter" => pane.submit_credentials(window, cx),
                    "space" if connect_focus.is_focused(window) => {
                        pane.submit_credentials(window, cx)
                    }
                    "escape" => {
                        pane.sign_in = None;
                        pane.fail(LinkFailure::Cancelled, "", cx);
                    }
                    "tab" => {
                        let at = stops.iter().position(|f| f.is_focused(window));
                        let next = if event.keystroke.modifiers.shift {
                            (at.unwrap_or(0) + stops.len() - 1) % stops.len()
                        } else {
                            at.map_or(0, |n| (n + 1) % stops.len())
                        };
                        window.focus(&stops[next]);
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
    }

    fn certificate_card(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let strings = self.locale.strings();
        let Some(question) = &self.certificate else {
            return div();
        };
        let label = |text| {
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(text)
        };
        let mut details = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT));
        for (field, value) in [
            (strings.desktop_certificate_subject, &question.subject),
            (strings.desktop_certificate_issuer, &question.issuer),
        ] {
            if !value.trim().is_empty() {
                details = details.child(
                    div()
                        .child(label(field))
                        .child(SharedString::from(value.clone())),
                );
            }
        }
        if !question.fingerprint.is_empty() {
            let octets: Vec<_> = question.fingerprint.split(':').collect();
            details = details.child(
                div().child(label(strings.trust_fingerprint)).child(
                    components::copy_on_click(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .font_family(crate::app::terminal::monospace_family())
                            .debug_selector(|| "desktop.certificate.fingerprint".to_owned()),
                        question.fingerprint.clone(),
                    )
                    .children(octets.chunks(16).map(|row| {
                        div().child(
                            row.chunks(4)
                                .map(|group| group.join(":"))
                                .collect::<Vec<_>>()
                                .join("  "),
                        )
                    })),
                ),
            );
        }
        let changed = self
            .previous_pin
            .as_ref()
            .is_some_and(|pin| pin != &question.fingerprint);
        if let Some(pin) = &self.previous_pin
            && pin != &question.fingerprint
        {
            details = details.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .debug_selector(|| "desktop.certificate.changed".to_owned())
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(Tone::Danger.text())
                            .child(strings.desktop_certificate_changed),
                    )
                    .child(
                        div()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(pin.clone()),
                    ),
            );
        }
        if !question.fingerprint.is_empty() {
            details = details.child(
                components::checkbox(
                    "desktop.certificate.remember",
                    strings.desktop_certificate_remember,
                    self.remember_certificate,
                    metrics,
                )
                .track_focus(&self.certificate_remember_focus)
                .focus(|style| {
                    style
                        .border_1()
                        .border_color(theme::swatch(palette::FOCUS_RING))
                })
                .on_click(cx.listener(|pane, _, _, cx| {
                    pane.remember_certificate = !pane.remember_certificate;
                    pane.pin_error = None;
                    cx.notify();
                })),
            );
        }
        if let Some(error) = &self.pin_error {
            details = details.child(
                div()
                    .debug_selector(|| "desktop.certificate.error".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .child(SharedString::from(error.clone())),
            );
        }
        let card_tone = if changed { Tone::Danger } else { Tone::Warning };
        components::status_card(
            card_tone,
            icons::icon(Icon::Lock, metrics.icon_size(), card_tone.text()).into_any_element(),
            div().child(strings.desktop_certificate_title),
            Some(div().child(SharedString::from(if question.host.is_empty() {
                self.target.target()
            } else {
                question.host.clone()
            }))),
            metrics,
        )
        .debug_selector(|| "desktop.certificate".to_owned())
        .child(
            details
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::compact_button(
                        strings.desktop_certificate_reject,
                        Variant::Secondary,
                        metrics,
                    )
                    .id(SharedString::from("desktop.certificate.reject"))
                    .track_focus(&self.certificate_reject_focus)
                    .focus(|style| {
                        style
                            .border_2()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .debug_selector(|| "desktop.certificate.reject".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus);
                        this.answer_certificate(false, cx);
                    })),
                )
                .child(
                    components::compact_button(
                        strings.desktop_certificate_trust,
                        Variant::Primary,
                        metrics,
                    )
                    .id(SharedString::from("desktop.certificate.trust"))
                    .track_focus(&self.certificate_trust_focus)
                    .focus(|style| {
                        style
                            .border_2()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .debug_selector(|| "desktop.certificate.trust".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus);
                        this.answer_certificate(true, cx);
                    })),
                ),
        )
    }
}

/// Windows sends no pixels for SYSPTR_DEFAULT. Use a white, dark-outlined
/// arrow until the server selects a specific (possibly user-customized) shape.
fn windows_arrow() -> &'static PointerShape {
    static ARROW: std::sync::OnceLock<PointerShape> = std::sync::OnceLock::new();
    ARROW.get_or_init(|| {
        let rows = [
            "#",
            "##",
            "#.#",
            "#..#",
            "#...#",
            "#....#",
            "#.....#",
            "#......#",
            "#.......#",
            "#........#",
            "#.........#",
            "#..........#",
            "#...........#",
            "#.......#####",
            "#...#...#",
            "#..# #...#",
            "#.#  #...#",
            "##    #...#",
            "#     #...#",
            "       ###",
        ];
        let mut pixels = vec![0; 16 * rows.len() * 4];
        for (y, row) in rows.iter().enumerate() {
            for (x, v) in row.bytes().enumerate() {
                let pixel = match v {
                    b'#' => [0, 0, 0, 255],
                    b'.' => [255; 4],
                    _ => continue,
                };
                pixels[(y * 16 + x) * 4..(y * 16 + x + 1) * 4].copy_from_slice(&pixel);
            }
        }
        PointerShape::Bitmap {
            width: 16,
            height: rows.len() as u16,
            hotspot: (0, 0),
            pixels: pixels.into(),
        }
    })
}

/// Round each shared source edge once in window coordinates. Rounding a tile's
/// position and width independently can leave a physical pixel unpainted.
fn desktop_tile_bounds(
    bounds: Bounds<Pixels>,
    desktop: (u32, u32),
    index: usize,
    scale: f32,
) -> Bounds<gpui::DevicePixels> {
    let (width, height) = desktop;
    let columns = width.div_ceil(DESKTOP_TILE);
    let x = index as u32 % columns * DESKTOP_TILE;
    let y = index as u32 / columns * DESKTOP_TILE;
    let edge = |origin: Pixels, length: Pixels, offset: u32, total: u32| {
        let position = origin + length * (offset.min(total) as f32 / total as f32);
        gpui::DevicePixels((f32::from(position) * scale).round() as i32)
    };
    let x_edge = |x| edge(bounds.left(), bounds.size.width, x, width);
    let y_edge = |y| edge(bounds.top(), bounds.size.height, y, height);
    Bounds::from_corners(
        gpui::point(x_edge(x), y_edge(y)),
        gpui::point(x_edge(x + DESKTOP_TILE), y_edge(y + DESKTOP_TILE)),
    )
}

/// Shows `cursor` while the pointer is over `element`.
///
/// GPUI has no cursor builder on a `Div` in this version: the element reads
/// [`gpui::Style::mouse_cursor`] at prepaint, so the field is set here and the
/// element is handed back to the builder chain. A later-painted child that sets
/// its own cursor (a button's pointing hand) wins over this one.
fn cursor_over(mut element: gpui::Div, cursor: CursorStyle) -> gpui::Div {
    element.style().mouse_cursor = Some(cursor);
    element
}

/// The pointer bit a GPUI button maps to, or None for a button the protocol does
/// not carry.
fn pointer_button(button: MouseButton) -> Option<Buttons> {
    match button {
        MouseButton::Left => Some(Buttons::LEFT),
        MouseButton::Middle => Some(Buttons::MIDDLE),
        MouseButton::Right => Some(Buttons::RIGHT),
        MouseButton::Navigate(_) => None,
    }
}

impl Render for DesktopPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = theme::metrics();
        if self.sign_in.is_some() {
            return self.sign_in_form(window, cx);
        }
        self.update_pointer_image(window, cx);
        if !self.watching_focus {
            // A picture that lost the keyboard may be showing a modifier the remote
            // side still thinks is held; letting go of everything is the only
            // honest thing to do before the keys go elsewhere (R17).
            self.watching_focus = true;
            let this = cx.entity().downgrade();
            window
                .on_focus_out(&self.focus, cx, move |_, _window, cx| {
                    let _ = this.update(cx, |pane, cx| {
                        pane.release_input();
                        cx.notify();
                    });
                })
                .detach();
            // Taking the keyboard, and the window becoming active again with the
            // picture focused, are the moments the user may be about to paste in a
            // remote program - by key or from its own menu - so this computer's
            // clipboard is offered then (R1-R4).
            let focused = cx.on_focus_in(&self.focus, window, |pane, _window, cx| {
                if pane.initial_clipboard == InitialClipboard::Ready && pane.share_clipboard(cx) {
                    pane.flush_input();
                }
                cx.notify();
            });
            let activated = cx.observe_window_activation(window, |pane, window, cx| {
                if !window.is_window_active() {
                    pane.release_input();
                }
                cx.notify();
                if window.is_window_active()
                    && pane.focus.is_focused(window)
                    && pane.initial_clipboard == InitialClipboard::Ready
                    && pane.share_clipboard(cx)
                {
                    pane.flush_input();
                    cx.notify();
                }
            });
            self.subscriptions.push(focused);
            self.subscriptions.push(activated);
        }
        // A hidden or minimised window sends no input anywhere, so the moment it
        // stops being the active one everything it may have held is let go (R17).
        // The flag makes that one transition, not one release per frame.
        let active = window.is_window_active();
        #[cfg(all(target_os = "macos", not(test)))]
        if active && self.is_live() && self.certificate.is_none() && self.focus.is_focused(window) {
            if self.hotkey_capture.is_none() {
                self.hotkey_capture = mac_hotkeys::Capture::acquire();
            }
        } else {
            self.hotkey_capture = None;
        }
        if self.was_active && !active {
            self.release_input();
        }
        self.was_active = active;
        self.update_picture(window, cx);
        if self.viewport.is_some()
            && !self.images.is_empty()
            && let Some((start, true)) = self.picture_trace
        {
            self.picture_trace = None;
            window.defer(cx, move |_, _| {
                eprintln!(
                    "rdp view: +{} ms drew first non-black desktop update",
                    start.elapsed().as_millis()
                )
            });
        }
        // First present the remote pixels. Reading and converting a Retina
        // screenshot on the local clipboard can itself take several frames.
        if self.initial_clipboard == InitialClipboard::WaitingForPicture && self.is_live() {
            self.initial_clipboard = InitialClipboard::Deferred;
            let pane = cx.entity().downgrade();
            window.defer(cx, move |window, app| {
                let _ = pane.update(app, |pane, cx| {
                    if pane.initial_clipboard != InitialClipboard::Deferred {
                        return;
                    }
                    pane.initial_clipboard = InitialClipboard::Ready;
                    if pane.is_live()
                        && window.is_window_active()
                        && pane.focus.is_focused(window)
                        && pane.share_clipboard(cx)
                    {
                        pane.flush_input();
                        cx.notify();
                    }
                });
            });
        }
        // Whether the picture is what the body shows. The status card below stands in
        // for it while it is absent, and the warning strip belongs over the picture
        // only: drawing both would say the same thing twice before the first frame.
        let has_picture = !self.images.is_empty();
        let show_status = self.certificate.is_none()
            && (self.phase != DesktopPhase::Connecting
                || self
                    .connection_wait
                    .as_ref()
                    .is_none_or(|wait| wait.due(cx)));
        let entity = cx.entity().downgrade();

        let mut body = div()
            .debug_selector(|| "desktop.body".to_owned())
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::swatch(palette::CANVAS))
            .key_context(crate::app::TERMINAL_KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_children_prepainted(move |bounds, window, app| {
                if let Some(bounds) = bounds.first().copied() {
                    let _ = entity.update(app, |pane, cx| {
                        pane.set_viewport(bounds, window.scale_factor(), cx);
                    });
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_mouse_down(MouseButton::Left, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_mouse_down(MouseButton::Middle, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.on_mouse_down(MouseButton::Right, event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.on_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.on_mouse_up(MouseButton::Left, event, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.on_mouse_up(MouseButton::Middle, event, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.on_mouse_up(MouseButton::Right, event, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key_down(event, window, cx);
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
                this.on_key_up(event, window, cx);
            }))
            .on_modifiers_changed(cx.listener(
                |this, event: &ModifiersChangedEvent, _window, cx| {
                    this.on_modifiers_changed(event, cx);
                },
            ))
            // The identity is what lets the pointer's arrival be observed: the bar
            // over the picture follows it, so it is out of the way of a remote screen
            // nobody is pointing at.
            .id(SharedString::from("desktop.body"))
            // The bar over the picture follows the pointer: over the pane it is drawn,
            // away from it the remote screen is left alone.
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if this.controls_hovered != *hovered {
                    this.controls_hovered = *hovered;
                    cx.notify();
                }
            }));

        #[cfg(test)]
        {
            self.presented_cursor = CursorStyle::Arrow;
        }
        if has_picture {
            // The image is drawn with the fit its own inverse expects, so the
            // pixel under the pointer is the pixel that was drawn there (R18).
            // At the Fit step that fit is GPUI's own Contain over the whole
            // pane; at a zoom step the picture is drawn at the size the
            // geometry says and moved by the pan, and the pane crops it.
            // Share the fitted and panned rectangle with pointer hit testing.
            // Bounds use window coordinates; the image is placed in its pane.
            let image = if let Some(viewport) = self.viewport {
                let rect = content_rect_in(viewport, self.surface.size(), self.zoom, self.pan);
                let mut picture_layer = div()
                    .absolute()
                    .overflow_hidden()
                    .left(rect.origin.x - viewport.origin.x)
                    .top(rect.origin.y - viewport.origin.y)
                    .w(rect.size.width)
                    .h(rect.size.height)
                    .debug_selector(|| "desktop.picture".to_owned())
                    .child(self.picture_tiles());
                let mut style = self.fallback_cursor();
                let shape = match &self.pointer_shape {
                    Some(PointerShape::Default)
                        if self.target.protocol() == shellune_core::ProtocolKind::Rdp =>
                    {
                        Some(windows_arrow())
                    }
                    other => other.as_ref(),
                };
                if self.is_live()
                    && self.certificate.is_none()
                    && let Some(PointerShape::Bitmap {
                        width,
                        height,
                        hotspot,
                        ..
                    }) = shape
                    && let Some(cursor) = &self.pointer_image
                {
                    let scale = if self.pointer_shape == Some(PointerShape::Default) {
                        1.0
                    } else {
                        f32::from(rect.size.width) / self.surface.size().0 as f32
                    };
                    #[cfg(target_os = "macos")]
                    let native_style = {
                        if !self
                            .native_cursor
                            .as_ref()
                            .is_some_and(|(old, _)| *old == scale)
                        {
                            self.native_cursor = window
                                .bitmap_cursor(cursor, *hotspot, scale)
                                .map(|c| (scale, c));
                        }
                        self.native_cursor.as_ref().map(|(_, c)| c.style())
                    };
                    #[cfg(not(target_os = "macos"))]
                    let native_style: Option<CursorStyle> = None;
                    if let Some(native) = native_style {
                        style = native;
                    } else {
                        let position = window.mouse_position();
                        if self.controls_hovered && !self.bar_hovered && rect.contains(&position) {
                            style = CursorStyle::None;
                            picture_layer = picture_layer.child(
                                img(cursor.clone())
                                    .absolute()
                                    .debug_selector(|| "desktop.pointer".to_owned())
                                    .left(
                                        position.x
                                            - rect.origin.x
                                            - px(scale * f32::from(hotspot.0)),
                                    )
                                    .top(
                                        position.y
                                            - rect.origin.y
                                            - px(scale * f32::from(hotspot.1)),
                                    )
                                    .w(px(scale * f32::from(*width)))
                                    .h(px(scale * f32::from(*height))),
                            );
                        }
                    }
                }
                #[cfg(test)]
                {
                    self.presented_cursor = style;
                }
                cursor_over(picture_layer, style).into_any_element()
            } else {
                div().size_full().into_any_element()
            };
            let surface = div()
                .flex_1()
                .min_h_0()
                .relative()
                .overflow_hidden()
                .debug_selector(|| "desktop.surface".to_owned())
                .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _window, cx| {
                    this.on_scroll(event, cx);
                }))
                .child(image);
            body = body.child(surface);
        } else {
            // The first child supplies the viewport used to dial at the negotiated size.
            body = body.child(div().flex_1());
        }
        // Register the GPUI text-input handler after the first child so
        // `on_children_prepainted` still measures the viewport from `bounds.first()`.
        let input_focus = self.focus.clone();
        let input_entity = cx.entity().clone();
        body = body.child(div().absolute().inset_0().child(canvas(
            move |bounds, _window, _cx| bounds,
            move |bounds, _prepaint, window, cx| {
                window.handle_input(
                    &input_focus,
                    ElementInputHandler::new(bounds, input_entity.clone()),
                    cx,
                );
            },
        )));
        // The floating controls belong to the pane, not the remote session (R2, R18).
        // When collapsed, a minimal top-center restore handle stays reachable so users
        // can expand the bar by pointer without memorizing shortcuts.
        if has_picture && self.is_live() && self.certificate.is_none() {
            if self.controls_shown() {
                #[cfg(test)]
                {
                    self.controls_frames += 1;
                }
                body = body.child(self.controls(metrics, window, cx));
            } else {
                if self.controls_collapsed {
                    body = body.child(self.controls_handle(metrics, cx));
                }
                if let Some(pill) = self.type_clipboard_pill(metrics, cx) {
                    body = body.child(
                        div()
                            .absolute()
                            .top(metrics.space(spacing::TIGHT))
                            .left_0()
                            .right_0()
                            .px(metrics.space(spacing::TIGHT))
                            .flex()
                            .justify_center()
                            .child(pill),
                    );
                }
            }
        }
        if has_picture && let Some(notice) = self.notice_strip(metrics, cx) {
            body = body.child(notice);
        }
        let ended_over_picture = has_picture && matches!(self.phase, DesktopPhase::Ended(_));
        if show_status && (!has_picture || self.reconnecting() || ended_over_picture) {
            body = body.child(
                div()
                    .absolute()
                    .inset_0()
                    .when(ended_over_picture, |overlay| {
                        overlay
                            .bg(theme::scrim())
                            .debug_selector(|| "desktop.ended.overlay".to_owned())
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(theme::enter(
                        self.status_card(metrics, cx),
                        "desktop.status.enter",
                        theme::Enter::Rise,
                    )),
            );
        }
        if self.certificate.is_some() {
            let card = self.certificate_card(metrics, cx);
            // The question is this window's, over a picture that may be hiding the
            // pointer: it keeps the arrow so the card can be read and answered.
            body = body.child(cursor_over(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(metrics.scale(spacing::LOOSE))
                    .child(
                        div()
                            .id("desktop.certificate.scroll")
                            .min_h_0()
                            .max_h_full()
                            .w_full()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(components::status_card_slot(card, metrics)),
                    ),
                CursorStyle::Arrow,
            ));
        }
        if self.surface.is_empty()
            && let DesktopPhase::Live = self.phase
        {
            // A live session with no picture yet is not a black screen without
            // explanation: the size is what it is waiting for.
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .p(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(self.target.target())),
            );
        }
        body
    }
}

impl DesktopPane {
    /// Keeps the space the picture is drawn in, clamps any zoomed pan in place
    /// (R4), and renegotiates the remote size when it changed.
    fn set_viewport(&mut self, bounds: Bounds<Pixels>, scale: f32, cx: &mut Context<Self>) {
        if self.viewport != Some(bounds) {
            self.viewport = Some(bounds);
            if !self.zoom.is_fit() {
                self.clamp_current_pan();
            }
            cx.notify();
        }
        let Some(size) = framebuffer_size(bounds.size, scale) else {
            return;
        };
        // If the framebuffer was capped, use its effective pixels per logical point.
        let percent = ((size.0 as f32 / f32::from(bounds.size.width)).min(scale) * 100.)
            .round()
            .clamp(100., 500.) as u32;
        if size != self.asked_size || percent != self.asked_scale {
            if let Some(link) = &self.link
                && (!self.phase.accepts_input() || link.resize(size.0, size.1, percent).is_err())
            {
                return;
            }
            self.asked_size = size;
            self.asked_scale = percent;
        }
        if self.pending_dial.is_some() {
            self.dial_pending(cx);
        }
    }
}

impl EntityInputHandler for DesktopPane {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|marked| 0..marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.pending_unicode_ascii = false;
        if self.marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_marked = self.marked.take().is_some();
        let force_unicode = std::mem::take(&mut self.pending_unicode_ascii);
        if self.sign_in.is_some()
            || self.certificate.is_some()
            || self.toolbar_cursor.is_some()
            || !self.can_send_input()
            || text.is_empty()
        {
            cx.notify();
            return;
        }
        // Single standard US ASCII characters committed outside an IME composition
        // travel as scancode press/release pairs so RDP servers without
        // `INPUT_FLAG_UNICODE` and physical-key consumers keep working. Non-ASCII
        // characters, multi-character IME commits, and non-US layout remappings
        // travel over the Unicode input channel.
        if !was_marked
            && !force_unicode
            && text.len() == 1
            && let Some(codes) = key_codes(text)
        {
            self.input.push_key(codes, true);
            self.input.push_key(codes, false);
        } else {
            self.input.push_unicode_text(text.to_owned());
        }
        self.flush_input();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_unicode_ascii = false;
        self.marked = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_owned())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        const IME_ANCHOR_WIDTH: f32 = 1.0;
        const IME_ANCHOR_HEIGHT: f32 = 20.0;
        Some(Bounds::new(
            element_bounds.origin,
            gpui::size(px(IME_ANCHOR_WIDTH), px(IME_ANCHOR_HEIGHT)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// Use the pane's physical pixels independently of local zoom or the previous
/// framebuffer's aspect ratio. Retain the aspect ratio when limiting a 5K/8K display.
fn framebuffer_size(size: gpui::Size<Pixels>, scale: f32) -> Option<(u32, u32)> {
    let w = f64::from(f32::from(size.width) * scale);
    let h = f64::from(f32::from(size.height) * scale);
    if w < 1.0 || h < 1.0 {
        return None;
    }
    let limit = (shellune_desktop::MAX_FRAME_BYTES as f64 / (4.0 * w * h))
        .sqrt()
        .min(8192.0 / w.max(h))
        .min(1.0);
    let w = ((w * limit).floor() as u32).clamp(200, 8192) & !1;
    let h = ((h * limit).floor() as u32).clamp(200, 8192);
    Some((w, h))
}

#[cfg(test)]
mod tile_tests {
    use super::*;
    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn retina_window_and_fullscreen_request_the_entire_physical_viewport() {
        assert_eq!(
            framebuffer_size(gpui::size(px(1120.), px(674.)), 2.),
            Some((2240, 1348))
        );
        assert_eq!(
            framebuffer_size(gpui::size(px(1470.), px(923.)), 2.),
            Some((2940, 1846))
        );
        assert_eq!(framebuffer_size(gpui::size(px(0.), px(400.)), 2.), None);
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn adjoining_tiles_cover_the_panned_desktop_at_fractional_dpi() {
        let bounds = Bounds::new(
            gpui::point(px(-13.25), px(47.4)),
            gpui::size(px(1243.2), px(810.1)),
        );
        let desktop = (2940, 1912);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let tile = |index| desktop_tile_bounds(bounds, desktop, index, scale);
            let cols = desktop.0.div_ceil(crate::app::desktop::DESKTOP_TILE) as usize;
            let count = cols * desktop.1.div_ceil(crate::app::desktop::DESKTOP_TILE) as usize;
            for index in 0..count {
                if index % cols < cols - 1 {
                    assert_eq!(tile(index).right(), tile(index + 1).left());
                }
                if index < 18 {
                    assert_eq!(tile(index).bottom(), tile(index + cols).top());
                }
            }
            assert_eq!(
                tile(0).left().0,
                (f32::from(bounds.left()) * scale).round() as i32
            );
            assert_eq!(
                tile(count - 1).right().0,
                (f32::from(bounds.right()) * scale).round() as i32
            );
            assert_eq!(
                tile(count - 1).bottom().0,
                (f32::from(bounds.bottom()) * scale).round() as i32
            );
        }
    }

    fn test_target() -> DesktopTarget {
        let config =
            shellune_core::RdpConfig::new("desk", "rdp.example.com", Some("alice")).unwrap();
        DesktopTarget::of_record(&shellune_core::ConnectionRecord::Rdp(config)).unwrap()
    }

    /// An RDP target dialled through a SOCKS5 proxy (R5).
    fn proxied_target() -> DesktopTarget {
        let mut config =
            shellune_core::RdpConfig::new("desk", "rdp.example.com", Some("alice")).unwrap();
        config.set_proxy(Some(
            shellune_core::ProxyConfig::new(
                shellune_core::ProxyKind::Socks5,
                "socks.corp".to_owned(),
                1080,
            )
            .unwrap(),
        ));
        DesktopTarget::of_record(&shellune_core::ConnectionRecord::Rdp(config)).unwrap()
    }

    fn proxy_refusal() -> shellune_ssh::ConnectError {
        shellune_ssh::ConnectError::Proxy {
            proxy: "socks.corp:1080".to_owned(),
            stage: shellune_ssh::ProxyStage::Auth,
        }
    }

    #[test]
    fn a_proxied_ending_names_the_side_that_failed_and_none_for_the_users_own() {
        for locale in [Locale::English, Locale::Chinese] {
            let strings = crate::app::copy::proxy_for(locale);
            // The proxy's own error leads, whatever the session reported after.
            for failure in [
                LinkFailure::Connect,
                LinkFailure::Io,
                LinkFailure::Cancelled,
            ] {
                let reason =
                    proxied_failure_reason(locale, failure, "socket closed", Some(proxy_refusal()))
                        .expect("the proxy failed");
                assert!(reason.starts_with(strings.phase_proxy_auth), "{reason}");
            }
            // A connection failure behind a working proxy is the host's.
            assert_eq!(
                proxied_failure_reason(locale, LinkFailure::Connect, "connection reset", None),
                Some(format!("{}: connection reset", strings.phase_target))
            );
            // The user's own ending, or one without a reason, names no side.
            for failure in [
                LinkFailure::Cancelled,
                LinkFailure::CertificateRejected,
                LinkFailure::RemoteClosed,
                LinkFailure::Io,
            ] {
                assert_eq!(proxied_failure_reason(locale, failure, "", None), None);
                assert_eq!(proxied_failure_reason(locale, failure, "  ", None), None);
            }
            for failure in [
                LinkFailure::Cancelled,
                LinkFailure::CertificateRejected,
                LinkFailure::Limit,
                LinkFailure::Internal,
            ] {
                assert_eq!(
                    proxied_failure_reason(locale, failure, "the layer's words", None),
                    None,
                    "{failure:?}"
                );
            }
        }
    }

    /// A proxied pane on a scripted link, in a window of its own.
    fn open_proxied(
        cx: &mut gpui::TestAppContext,
        link: crate::app::desktop::scripted::ScriptedLink,
    ) -> (gpui::Entity<DesktopPane>, &mut gpui::VisualTestContext) {
        cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                proxied_target(),
                Box::new(link),
                Locale::English,
                test_trust_store(),
                cx,
            )
        })
    }

    #[gpui::test]
    async fn a_proxied_pane_blames_neither_side_for_a_cancel_and_names_the_failed_side(
        cx: &mut gpui::TestAppContext,
    ) {
        let phase_target = crate::app::copy::proxy_for(Locale::English).phase_target;
        let phase_proxy = crate::app::copy::proxy_for(Locale::English).phase_proxy_auth;
        // Cancelling while connecting: no side is blamed.
        let (link, _) = crate::app::desktop::scripted::ScriptedLink::new(Vec::new());
        let (pane, window) = open_proxied(cx, link);
        window.update(|_window, app| {
            pane.update(app, |pane, cx| pane.cancel_connect(cx));
            let pane = pane.read(app);
            assert!(matches!(pane.phase(), DesktopPhase::Ended(_)));
            assert_eq!(pane.layer_reason(), None, "a cancel names no side");
        });

        // A session closing without a reason names no side either.
        let (link, _) = crate::app::desktop::scripted::ScriptedLink::new(vec![LinkEvent::State {
            state: LinkState::Closed,
            failure: LinkFailure::None,
            detail: 0,
            reason: String::new(),
        }]);
        let (pane, window) = open_proxied(cx, link);
        window.update(|_window, app| {
            pane.update(app, |pane, cx| pane.pump_once(cx));
            let pane = pane.read(app);
            assert!(matches!(pane.phase(), DesktopPhase::Ended(_)));
            assert_eq!(pane.layer_reason(), None);
        });

        // The host failing behind a working proxy is the host's failure.
        let (link, _) = crate::app::desktop::scripted::ScriptedLink::new(vec![LinkEvent::State {
            state: LinkState::Failed(LinkFailure::Connect),
            failure: LinkFailure::Connect,
            detail: 0,
            reason: "connection reset by peer".to_owned(),
        }]);
        let (pane, window) = open_proxied(cx, link);
        window.update(|_window, app| {
            pane.update(app, |pane, cx| pane.pump_once(cx));
            assert_eq!(
                pane.read(app).layer_reason(),
                Some(format!("{phase_target}: connection reset by peer").as_str())
            );
        });

        // The proxy refusing the sign-in is the proxy's failure, and its password is
        // nowhere in the card.
        let (link, _) = crate::app::desktop::scripted::ScriptedLink::new(vec![LinkEvent::State {
            state: LinkState::Failed(LinkFailure::Io),
            failure: LinkFailure::Io,
            detail: 0,
            reason: "the connection closed".to_owned(),
        }]);
        let (pane, window) = open_proxied(cx, link.with_proxy_failure(proxy_refusal()));
        window.update(|_window, app| {
            pane.update(app, |pane, cx| pane.pump_once(cx));
            let reason = pane.read(app).layer_reason().expect("a reason").to_owned();
            assert!(reason.starts_with(phase_proxy), "{reason}");
            assert!(reason.contains("socks.corp:1080"), "{reason}");
            assert!(!reason.contains(phase_target), "{reason}");
        });
    }

    fn test_trust_store() -> shellune_storage::TrustStore {
        let path = std::env::temp_dir().join(format!(
            "shellune-desktop-pane-test-{}.toml",
            std::process::id()
        ));
        shellune_storage::TrustStore::at(path)
    }

    fn live_frame_events(bgra: [u8; 4], size: (u32, u32)) -> Vec<LinkEvent> {
        vec![
            LinkEvent::State {
                state: LinkState::Connected,
                failure: LinkFailure::None,
                detail: 0,
                reason: String::new(),
            },
            LinkEvent::Frame(crate::app::desktop::scripted::solid(
                0,
                0,
                size.0 as i32,
                size.1 as i32,
                size,
                bgra,
            )),
        ]
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn desktop_phase_splits_wants_poll_and_accepts_input() {
        assert!(!DesktopPhase::NotStarted.wants_poll());
        assert!(!DesktopPhase::NotStarted.accepts_input());
        assert!(DesktopPhase::Connecting.wants_poll());
        assert!(!DesktopPhase::Connecting.accepts_input());
        assert!(DesktopPhase::Live.wants_poll());
        assert!(DesktopPhase::Live.accepts_input());
        let ended = DesktopPhase::Ended(SessionFailure::ConnectionLost);
        assert!(!ended.wants_poll());
        assert!(!ended.accepts_input());
    }

    #[gpui::test]
    #[ignore = "opt-in RDP/VNC test"]
    async fn set_viewport_clamps_pan_in_place_and_preserves_zoom(cx: &mut gpui::TestAppContext) {
        let (link, _log) = crate::app::desktop::scripted::ScriptedLink::new(live_frame_events(
            [10, 20, 30, 255],
            (1600, 900),
        ));
        let (pane, cx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                test_target(),
                Box::new(link),
                Locale::default(),
                test_trust_store(),
                cx,
            )
        });
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                pane.zoom_toggle(cx);
                assert_eq!(pane.zoom(), DesktopZoom::Percent(100));
                pane.set_viewport(
                    Bounds::new(
                        gpui::point(px(0.0), px(0.0)),
                        gpui::size(px(800.0), px(600.0)),
                    ),
                    1.0,
                    cx,
                );
                pane.pan_by(500.0, 500.0, cx);
                assert_eq!(pane.pan(), (400.0, 150.0));

                // Growing viewport clamps pan in place so the next opposite pan has zero lag.
                pane.set_viewport(
                    Bounds::new(
                        gpui::point(px(0.0), px(0.0)),
                        gpui::size(px(1400.0), px(800.0)),
                    ),
                    1.0,
                    cx,
                );
                assert_eq!(pane.zoom(), DesktopZoom::Percent(100));
                assert_eq!(pane.pan(), (100.0, 50.0));
                pane.pan_by(-40.0, 0.0, cx);
                assert_eq!(pane.pan(), (60.0, 50.0));

                // Fit zoom stays Fit across viewport changes.
                pane.zoom_fit(cx);
                pane.set_viewport(
                    Bounds::new(
                        gpui::point(px(0.0), px(0.0)),
                        gpui::size(px(1000.0), px(700.0)),
                    ),
                    1.0,
                    cx,
                );
                assert_eq!(pane.zoom(), DesktopZoom::Fit);
                assert_eq!(pane.pan(), (0.0, 0.0));
            });
        });
    }

    #[gpui::test]
    #[ignore = "opt-in RDP/VNC test"]
    async fn toolbar_auto_hides_leaves_zero_hitbox_and_recovers_without_side_effects(
        cx: &mut gpui::TestAppContext,
    ) {
        // Match the window aspect ratio so the top-center toolbar area sits
        // directly over remote desktop pixels rather than a letterbox margin.
        let (link, log) = crate::app::desktop::scripted::ScriptedLink::new(live_frame_events(
            [40, 50, 60, 255],
            (1120, 720),
        ));
        let (pane, cx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                test_target(),
                Box::new(link),
                Locale::default(),
                test_trust_store(),
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(1120.0), px(720.0)));
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
            });
        });
        cx.run_until_parked();

        // First frame reveals the toolbar.
        assert!(cx.update(|_window, app| pane.read(app).controls_shown_for_test()));
        let top_center = cx.update(|_window, app| {
            let vp = pane.read(app).viewport.expect("viewport measured");
            gpui::point(vp.left() + vp.size.width / 2.0, vp.top() + px(8.0))
        });

        // Auto-hide removes the toolbar completely from the element tree.
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| pane.trigger_controls_auto_hide_for_test(cx));
        });
        cx.run_until_parked();
        let frames_hidden = cx.update(|_window, app| {
            assert!(!pane.read(app).controls_shown_for_test());
            pane.read(app).controls_frames_for_test()
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, app| pane.read(app).controls_frames_for_test()),
            frames_hidden,
            "hidden toolbar must not be rendered in subsequent frames"
        );

        // Clicking the former top-center toolbar area reaches the remote desktop directly.
        let before_click = log.lock().unwrap().inputs.len();
        cx.simulate_mouse_down(top_center, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(top_center, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(
            log.lock().unwrap().inputs[before_click..]
                .iter()
                .any(|input| matches!(
                    input,
                    crate::app::desktop::DesktopInput::Pointer { buttons, .. }
                        if buttons.contains(Buttons::LEFT)
                )),
            "clicking top-center while toolbar is hidden must pass through to remote desktop"
        );

        // Moving pointer into top-center hotzone reveals the toolbar without sending clicks/keys.
        let before_reveal = log.lock().unwrap().inputs.len();
        cx.simulate_mouse_move(top_center, None, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.update(|_window, app| pane.read(app).controls_shown_for_test()));
        assert!(
            !log.lock().unwrap().inputs[before_reveal..]
                .iter()
                .any(|input| {
                    matches!(input, crate::app::desktop::DesktopInput::Key { .. })
                        || matches!(
                            input,
                            crate::app::desktop::DesktopInput::Pointer { buttons, .. }
                                if buttons.any_button()
                        )
                }),
            "top-center reveal must not emit spurious clicks or keys"
        );

        // Alt+Shift+T toggles toolbar off and back on with zero remote key side effects.
        let before_shortcut = log.lock().unwrap().inputs.len();
        cx.simulate_keystrokes("alt-shift-t");
        cx.run_until_parked();
        assert!(cx.update(|_window, app| {
            !pane.read(app).controls_shown_for_test()
                && pane.read(app).controls_collapsed_for_test()
        }));
        cx.simulate_keystrokes("alt-shift-t");
        cx.run_until_parked();
        assert!(cx.update(|_window, app| {
            pane.read(app).controls_shown_for_test()
                && !pane.read(app).controls_collapsed_for_test()
        }));
        assert!(
            !log.lock().unwrap().inputs[before_shortcut..]
                .iter()
                .any(|input| matches!(input, crate::app::desktop::DesktopInput::Key { .. })),
            "Alt+Shift+T must not forward any key to the remote desktop"
        );
    }

    #[gpui::test]
    #[ignore = "opt-in RDP/VNC test"]
    async fn non_live_blocks_input_and_manual_reconnect_preserves_last_frame(
        cx: &mut gpui::TestAppContext,
    ) {
        let (first_link, first_log) = crate::app::desktop::scripted::ScriptedLink::new(Vec::new());
        let feed = first_link.feed();
        let (pane, cx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                test_target(),
                Box::new(first_link),
                Locale::default(),
                test_trust_store(),
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        cx.run_until_parked();

        // While Connecting, keyboard input is strictly blocked and never enqueued.
        cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
        cx.simulate_keystrokes("a");
        cx.run_until_parked();
        assert!(cx.update(|_window, app| pane.read(app).input.is_empty()));
        assert!(first_log.lock().unwrap().inputs.is_empty());

        // First frame transitions to Live.
        feed.feed(live_frame_events([11, 22, 33, 255], (640, 480)));
        cx.update(|_window, app| pane.update(app, |pane, cx| assert!(pane.pump_once(cx))));
        cx.run_until_parked();
        assert!(cx.update(|_window, app| pane.read(app).is_live()));
        assert_eq!(
            cx.update(|_window, app| pane.read(app).surface().pixels()[0..4].to_vec()),
            vec![11, 22, 33, 255]
        );

        // Failing clears any residual input queue while keeping the last frame visible.
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.input.push_key(key_codes("a").unwrap(), true);
                pane.fail(LinkFailure::Io, "socket lost pwd=secret123", cx);
                assert!(pane.input.is_empty());
                assert!(!pane.surface().is_empty());
            });
        });

        // Manual reconnect via attach() preserves the last frame and blocks input until first frame.
        let (second_link, second_log) =
            crate::app::desktop::scripted::ScriptedLink::new(Vec::new());
        let second_feed = second_link.feed();
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.input.push_key(key_codes("b").unwrap(), true);
                pane.attach(Box::new(second_link), cx);
                assert!(pane.reconnecting());
                assert!(pane.input.is_empty());
                assert!(!pane.surface().is_empty());
            });
        });
        cx.simulate_keystrokes("c");
        cx.run_until_parked();
        assert!(cx.update(|_window, app| pane.read(app).input.is_empty()));
        assert!(second_log.lock().unwrap().inputs.is_empty());

        // First frame of the reconnected session atomically replaces the old picture.
        second_feed.feed(live_frame_events([77, 88, 99, 255], (640, 480)));
        cx.update(|_window, app| pane.update(app, |pane, cx| assert!(pane.pump_once(cx))));
        cx.run_until_parked();
        assert!(cx.update(|_window, app| pane.read(app).is_live()));
        assert_eq!(
            cx.update(|_window, app| pane.read(app).surface().pixels()[0..4].to_vec()),
            vec![77, 88, 99, 255]
        );
    }

    #[gpui::test]
    #[ignore = "opt-in RDP/VNC test"]
    async fn dismiss_notices_returns_focus_and_rejections_are_sanitized(
        cx: &mut gpui::TestAppContext,
    ) {
        let (link, _log) = crate::app::desktop::scripted::ScriptedLink::new(live_frame_events(
            [1, 2, 3, 255],
            (640, 480),
        ));
        let (pane, cx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                test_target(),
                Box::new(link),
                Locale::default(),
                test_trust_store(),
                cx,
            )
        });
        cx.update(|window, app| {
            let other_focus = app.focus_handle();
            window.focus(&other_focus);
            pane.update(app, |pane, cx| {
                pane.show_send_problem("temporary send error", cx);
                assert!(pane.send_problem().is_some());
                pane.dismiss_notices(window, cx);
                assert!(pane.send_problem().is_none());
                assert!(pane.focus_handle().is_focused(window));
            });
        });

        // Sign-in rejection reason is sanitized before storage and render.
        let (auth_link, _log) =
            crate::app::desktop::scripted::ScriptedLink::new(vec![LinkEvent::State {
                state: LinkState::Failed(LinkFailure::Authentication),
                failure: LinkFailure::Authentication,
                detail: 0,
                reason: "rejected rdp://alice:s3cr3t@host:3389 pwd=p1 passwd=p2".to_owned(),
            }]);
        let (auth_pane, cx) = cx.add_window_view(|_window, cx| {
            let mut pane = DesktopPane::with_link(
                test_target(),
                Box::new(auth_link),
                Locale::default(),
                test_trust_store(),
                cx,
            );
            pane.provided_password = true;
            pane
        });
        cx.update(|_window, app| {
            auth_pane.update(app, |pane, cx| {
                let _ = pane.pump_once(cx);
                let rejection = pane
                    .sign_in
                    .as_ref()
                    .and_then(|s| s.rejection.as_deref())
                    .expect("sign-in form opened with rejection");
                assert!(!rejection.contains("s3cr3t"), "{rejection}");
                assert!(!rejection.contains("p1"), "{rejection}");
                assert!(!rejection.contains("p2"), "{rejection}");
                assert!(rejection.contains("pwd=<hidden>"), "{rejection}");
                assert!(rejection.contains("passwd=<hidden>"), "{rejection}");
            });
        });
    }

    #[gpui::test]
    async fn ime_commits_and_non_us_chars_route_to_unicode_while_shortcuts_stay_scancodes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::app::desktop::DesktopInput;

        let (link, log) = crate::app::desktop::scripted::ScriptedLink::new(live_frame_events(
            [10, 20, 30, 255],
            (800, 600),
        ));
        let (pane, cx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                test_target(),
                Box::new(link),
                Locale::default(),
                test_trust_store(),
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        cx.update(|window, app| {
            window.focus(pane.read(app).focus_handle());
            pane.update(app, |pane, cx| {
                // Before Live, IME commits are ignored.
                pane.replace_text_in_range(None, "未连接", window, cx);
                assert!(pane.pump_once(cx));
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert!(log.lock().unwrap().inputs.is_empty());

        // Plain keydown without pre-setting `self.marked` MUST leave propagation open
        // so GPUI forwards the keystroke to the registered `ElementInputHandler`
        // (and on macOS/Windows to NSTextInputContext / TranslateMessage so IME
        // composition can activate). Passing `key: "n"` with `key_char: Some("你")`
        // proves `on_key_down` did NOT stop propagation on `'n'` to emit a raw Latin
        // scancode: the only path that delivers `"你"` is `ElementInputHandler`.
        let before_ime_start = log.lock().unwrap().inputs.len();
        let handled = cx.update(|window, app| {
            window.dispatch_keystroke(
                gpui::Keystroke {
                    modifiers: Modifiers::default(),
                    key: "n".to_owned(),
                    key_char: Some("你".to_owned()),
                },
                app,
            )
        });
        assert!(handled);
        assert_eq!(
            log.lock().unwrap().inputs[before_ime_start..],
            [DesktopInput::UnicodeText("你".to_owned())],
            "plain printable keydown must propagate to the registered ElementInputHandler"
        );

        // Full GPUI `dispatch_keystroke` on a plain US letter propagates through
        // `on_key_down` into the registered `ElementInputHandler` and sends one
        // scancode press+release pair (preserving non-Unicode RDP compatibility).
        let before_ascii = log.lock().unwrap().inputs.len();
        let a = key_codes("a").expect("a");
        let handled = cx.update(|window, app| {
            window.dispatch_keystroke(gpui::Keystroke::parse("a").unwrap(), app)
        });
        assert!(handled);
        assert_eq!(
            log.lock().unwrap().inputs[before_ascii..],
            [
                DesktopInput::Key {
                    codes: a,
                    down: true,
                },
                DesktopInput::Key {
                    codes: a,
                    down: false,
                },
            ]
        );

        // IME pre-edit composition marks text without sending premature keys,
        // and final commit delivers UnicodeText.
        let before_ime = log.lock().unwrap().inputs.len();
        cx.update(|window, app| {
            pane.update(app, |pane, cx| {
                pane.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                assert_eq!(pane.marked_text_range(window, cx), Some(0..5));
                pane.replace_text_in_range(None, "你好，世界！", window, cx);
                assert_eq!(pane.marked_text_range(window, cx), None);
            });
        });
        assert_eq!(
            log.lock().unwrap().inputs[before_ime..],
            [DesktopInput::UnicodeText("你好，世界！".to_owned())]
        );

        // Non-US characters and non-US shifted remappings dispatched via GPUI
        // `window.dispatch_keystroke` flow through `ElementInputHandler` to UnicodeText.
        let before_non_us = log.lock().unwrap().inputs.len();
        cx.update(|window, app| {
            assert!(window.dispatch_keystroke(
                gpui::Keystroke {
                    modifiers: Modifiers::default(),
                    key: "€".to_owned(),
                    key_char: Some("€".to_owned()),
                },
                app,
            ));
            // Non-US layout producing '"' on Shift+2 (US produces '@').
            assert!(window.dispatch_keystroke(
                gpui::Keystroke {
                    modifiers: Modifiers {
                        shift: true,
                        ..Modifiers::default()
                    },
                    key: "2".to_owned(),
                    key_char: Some("\"".to_owned()),
                },
                app,
            ));
        });
        assert_eq!(
            log.lock().unwrap().inputs[before_non_us..],
            [
                DesktopInput::UnicodeText("€".to_owned()),
                DesktopInput::UnicodeText("\"".to_owned()),
            ]
        );

        // Shortcuts (Ctrl+C, Alt+Tab) are consumed immediately in `on_key_down`
        // (stopping propagation before `ElementInputHandler`) and stay on scancodes.
        let before_shortcuts = log.lock().unwrap().inputs.len();
        cx.update(|window, app| {
            assert!(window.dispatch_keystroke(
                gpui::Keystroke {
                    modifiers: Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                    key: "c".to_owned(),
                    key_char: Some("你".to_owned()),
                },
                app,
            ));
        });
        cx.simulate_keystrokes("alt-tab");
        cx.run_until_parked();
        let c = key_codes("c").expect("c");
        let tab = key_codes("tab").expect("tab");
        assert!(
            log.lock().unwrap().inputs[before_shortcuts..]
                .iter()
                .all(|input| matches!(input, DesktopInput::Key { .. })),
            "shortcuts must stay on scancode path without entering IME: {:?}",
            &log.lock().unwrap().inputs[before_shortcuts..]
        );
        assert!(
            log.lock().unwrap().inputs[before_shortcuts..].contains(&DesktopInput::Key {
                codes: c,
                down: true,
            })
        );
        assert!(
            log.lock().unwrap().inputs[before_shortcuts..].contains(&DesktopInput::Key {
                codes: tab,
                down: true,
            })
        );
    }

    fn audio_rdp_target(enabled: bool) -> DesktopTarget {
        let mut config =
            shellune_core::RdpConfig::new("desk-audio", "rdp.example.com", Some("alice")).unwrap();
        config.set_audio(enabled);
        DesktopTarget::of_record(&shellune_core::ConnectionRecord::Rdp(config)).unwrap()
    }

    fn audio_vnc_target(enabled: bool) -> DesktopTarget {
        let mut config = shellune_core::VncConfig::new("vnc-audio", "vnc.example.com").unwrap();
        config.set_audio(enabled);
        DesktopTarget::of_record(&shellune_core::ConnectionRecord::Vnc(config)).unwrap()
    }

    #[gpui::test]
    async fn desktop_audio_toolbar_hidden_when_off_and_toggles_mute_when_on(
        cx: &mut gpui::TestAppContext,
    ) {
        // Default (audio off): button is not drawn and state stays Disabled.
        let (off_link, _off_log) = crate::app::desktop::scripted::ScriptedLink::new(
            live_frame_events([10, 20, 30, 255], (640, 480)),
        );
        let (off_pane, vcx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                audio_rdp_target(false),
                Box::new(off_link),
                Locale::English,
                test_trust_store(),
                cx,
            )
        });
        vcx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        vcx.update(|_window, app| {
            off_pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                pane.reveal_controls(cx);
                assert_eq!(pane.audio_state(), &AudioState::Disabled);
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("desktop.controls").is_some());
        assert!(
            vcx.debug_bounds("desktop.audio").is_none(),
            "audio control must stay hidden when remote audio is disabled"
        );

        // Audio enabled: Playing -> click Muted -> click Playing, propagating to link.
        let mut events = live_frame_events([10, 20, 30, 255], (640, 480));
        events.push(LinkEvent::AudioState(AudioState::Playing));
        let (on_link, on_log) = crate::app::desktop::scripted::ScriptedLink::new(events);
        let (on_pane, vcx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                audio_rdp_target(true),
                Box::new(on_link),
                Locale::Chinese,
                test_trust_store(),
                cx,
            )
        });
        vcx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        vcx.update(|_window, app| {
            on_pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                pane.reveal_controls(cx);
                assert_eq!(pane.audio_state(), &AudioState::Playing);
                assert!(!pane.is_audio_muted());
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();
        let audio_btn = vcx
            .debug_bounds("desktop.audio")
            .expect("audio toolbar control should render when enabled");
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_window, app| {
            let pane = on_pane.read(app);
            assert_eq!(pane.audio_state(), &AudioState::Muted);
            assert!(pane.is_audio_muted());
        });
        assert_eq!(on_log.lock().unwrap().audio_muted, vec![true]);

        // Clicking again unmutes.
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_window, app| {
            let pane = on_pane.read(app);
            assert_eq!(pane.audio_state(), &AudioState::Playing);
            assert!(!pane.is_audio_muted());
        });
        assert_eq!(on_log.lock().unwrap().audio_muted, vec![true, false]);
    }

    #[gpui::test]
    async fn desktop_audio_degrades_gracefully_for_unsupported_vnc_and_missing_device(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut events = live_frame_events([40, 50, 60, 255], (640, 480));
        events.push(LinkEvent::AudioState(AudioState::UnsupportedByServer));
        let (link, log) = crate::app::desktop::scripted::ScriptedLink::new(events);
        let feed = link.feed();
        let (pane, vcx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                audio_vnc_target(true),
                Box::new(link),
                Locale::English,
                test_trust_store(),
                cx,
            )
        });
        vcx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        vcx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                pane.reveal_controls(cx);
                assert!(
                    pane.is_live(),
                    "video must remain live without server audio"
                );
                assert_eq!(pane.audio_state(), &AudioState::UnsupportedByServer);
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();
        let audio_btn = vcx
            .debug_bounds("desktop.audio")
            .expect("status button stays visible to explain server lacks audio");
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        assert!(
            log.lock().unwrap().audio_muted.is_empty(),
            "clicking unsupported audio indicator must not send mute commands"
        );

        // DeviceUnavailable degrades cleanly without interrupting live video.
        feed.feed(vec![LinkEvent::AudioState(AudioState::DeviceUnavailable(
            "no audio backend".to_owned(),
        ))]);
        vcx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                assert!(pane.is_live());
                assert_eq!(
                    pane.audio_state(),
                    &AudioState::DeviceUnavailable("no audio backend".to_owned())
                );
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        assert!(log.lock().unwrap().audio_muted.is_empty());
    }

    #[gpui::test]
    async fn desktop_audio_pending_mute_roundtrip_and_late_pending_event(
        cx: &mut gpui::TestAppContext,
    ) {
        let events = live_frame_events([15, 25, 35, 255], (640, 480));
        let (link, log) = crate::app::desktop::scripted::ScriptedLink::new(events);
        let feed = link.feed();
        let (pane, vcx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(
                audio_rdp_target(true),
                Box::new(link),
                Locale::English,
                test_trust_store(),
                cx,
            )
        });
        vcx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        vcx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                pane.reveal_controls(cx);
                assert_eq!(pane.audio_state(), &AudioState::Pending);
                assert!(!pane.is_audio_muted());
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        // Mute while still Pending.
        let audio_btn = vcx
            .debug_bounds("desktop.audio")
            .expect("audio control should render while Pending");
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_window, app| {
            let pane = pane.read(app);
            assert_eq!(pane.audio_state(), &AudioState::Muted);
            assert!(pane.is_audio_muted());
        });
        assert_eq!(log.lock().unwrap().audio_muted, vec![true]);

        // A late LinkEvent::AudioState(Pending) (e.g. RDP on_connected) must not
        // overwrite Muted or invert the next mute toggle.
        feed.feed(vec![LinkEvent::AudioState(AudioState::Pending)]);
        vcx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                assert_eq!(pane.audio_state(), &AudioState::Muted);
                assert!(pane.is_audio_muted());
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        // Unmuting while still Pending must restore Pending (never fabricate Playing).
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_window, app| {
            let pane = pane.read(app);
            assert_eq!(pane.audio_state(), &AudioState::Pending);
            assert!(!pane.is_audio_muted());
        });
        assert_eq!(log.lock().unwrap().audio_muted, vec![true, false]);

        // Once backend confirms Playing, mute -> unmute restores Playing.
        feed.feed(vec![LinkEvent::AudioState(AudioState::Playing)]);
        vcx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                assert!(pane.pump_once(cx));
                assert_eq!(pane.audio_state(), &AudioState::Playing);
                assert!(!pane.is_audio_muted());
            });
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_window, app| {
            assert_eq!(pane.read(app).audio_state(), &AudioState::Muted);
        });
        vcx.simulate_click(audio_btn.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_window, app| {
            assert_eq!(pane.read(app).audio_state(), &AudioState::Playing);
            assert!(!pane.read(app).is_audio_muted());
        });
        assert_eq!(
            log.lock().unwrap().audio_muted,
            vec![true, false, true, false]
        );
    }

    #[gpui::test]
    async fn t5_a2_p2_narrow_720x480_desktop_controls_fit_without_clipping(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut config =
            shellune_core::RdpConfig::new("desk-narrow", "rdp.example.com", Some("alice")).unwrap();
        config.set_audio(true);
        config.set_drive_folder(Some("/tmp/shared-drive")).unwrap();
        let rdp = DesktopTarget::of_record(&shellune_core::ConnectionRecord::Rdp(config)).unwrap();
        let mut events = live_frame_events([30, 40, 50, 255], (1920, 1080));
        events.push(LinkEvent::AudioState(AudioState::Playing));
        let (link, _log) = crate::app::desktop::scripted::ScriptedLink::new(events);
        let (pane, vcx) = cx.add_window_view(|_window, cx| {
            DesktopPane::with_link(rdp, Box::new(link), Locale::Chinese, test_trust_store(), cx)
        });

        // 720x480 window with 48px left rail leaves ~672px for the desktop pane.
        for width in [672.0_f32, 540.0_f32] {
            vcx.simulate_resize(gpui::size(px(width), px(480.0)));
            vcx.update(|_window, app| {
                pane.update(app, |pane, cx| {
                    let _ = pane.pump_once(cx);
                    pane.reveal_controls(cx);
                });
            });
            vcx.refresh().unwrap();
            vcx.run_until_parked();
            // Second refresh after prepaint updates `self.viewport` to the resized pane bounds.
            vcx.refresh().unwrap();
            vcx.run_until_parked();

            let body = vcx
                .debug_bounds("desktop.body")
                .expect("desktop.body should render");
            let controls = vcx
                .debug_bounds("desktop.controls")
                .expect("desktop.controls should render");
            assert!(
                controls.left() >= body.left() - px(1.0)
                    && controls.right() <= body.right() + px(1.0)
                    && controls.bottom() <= body.bottom() + px(1.0),
                "at width={width}, desktop.controls ({controls:?}) must stay within desktop.body ({body:?})"
            );
            for selector in [
                "desktop.status_badge",
                "desktop.drive_badge",
                "desktop.type_clipboard",
                "desktop.screenshot.save",
                "desktop.audio",
                "desktop.fullscreen",
                "desktop.controls.collapse",
            ] {
                let bounds = vcx
                    .debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{selector} must render at width={width}"));
                assert!(
                    bounds.left() >= body.left() - px(1.0)
                        && bounds.right() <= body.right() + px(1.0)
                        && bounds.bottom() <= body.bottom() + px(1.0),
                    "at width={width}, {selector} ({bounds:?}) clipped outside desktop.body ({body:?})"
                );
            }
        }
    }
}
