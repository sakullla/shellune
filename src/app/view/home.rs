//! The hosts home (ADR-3): a sidebar of places, one toolbar with the page's only search,
//! and one virtualized list.
//!
//! The page is drawn from one row model (crate::app::hosts::HostList): the hosts and the
//! other connections the place, the search and the filters keep, flattened into rows that
//! name a HostId. The rows are drawn through gpui's uniform_list, which asks for the slice
//! it is about to show instead of the whole list, so five thousand saved hosts cost the
//! elements of the visible screen and nothing more (R18, ADR-8). One item of that list is
//! a line of one to four hosts, as many as the page has room for.
//!
//! Three properties hold at every window width:
//!
//! * a row is identified by its host, never by its position, so a search, a sort or a
//!   reload cannot move a selection onto another host;
//! * there is one search on the page. It filters the list as it is typed, and text that
//!   reads as `user@host[:port]` puts a "connect to …" row on top that Enter dials;
//! * nothing here asks a server anything. The connection state the rows show and the
//!   status filter narrows by are read from the sessions this window already has and the
//!   recent-connection log the host file carries.

mod entries;
mod group_defaults;
mod record;
mod recovery;

pub(super) use entries::{
    EntryStep, entry_columns, entry_line, entry_line_height, entry_line_height_for,
    entry_list_frame, entry_menu_position,
};
pub(crate) use group_defaults::GroupDefaultsModal;

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::rc::Rc;
use std::sync::LazyLock;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, Entity, FocusHandle, IntoElement, Pixels, Point, Render,
    SharedString, Stateful, WeakEntity, Window, div, px, uniform_list,
};
use shellune_core::{
    AuthMethodKind, ConnectionRecord, GroupPath, HostConfig, HostId, ProtocolKind, ProxyConfig,
    Session, SessionId, SessionKind, SessionState, TabAccent, TelnetConfig, X11Forwarding,
};

use super::shell::ModalContent;
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy::{self, UxStrings};
use crate::app::hosts::{
    GroupAction, HomeSection, HostBulkEditDraft, HostList, HostListRow, HostProtocolFilter,
    HostSessionChoice, HostSort, HostStatusFilter, HostView, QuickTarget, QuickTargetParse,
    QuickTargetRejectReason, SidebarGroupRow, all_host_tags, format_unix, parse_quick_target,
    parse_quick_target_detailed, ssh_address,
};
use crate::app::icons::{self, Icon};
use crate::app::nav::Destination;
use crate::app::remote::{ChainDraft, MethodChoice};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Elevated as _, Metrics, Tone, palette, spacing};
use crate::app::view::ShelluneView;
use crate::app::workspace::SectionState;
use shellune_storage::HostBook;

/// How many groups the sidebar needs before it offers to filter them.
const GROUP_LOCATOR_FROM: usize = 8;

/// How far one level of the group tree is indented, before zoom.
const GROUP_INDENT: f32 = 12.0;

/// The hover group of a sidebar group row, which reveals the row's "⋯".
const GROUP_ROW: &str = "hosts-tree-row";

/// The window height below which the page scrolls as one column, before zoom.
pub(super) const SHORT_HEIGHT: f32 = 320.0;

/// How far the pointer may slip during a press that opens a record. Further than this
/// it is a drag that ended where it began, and nobody asked to connect.
const PRESS_SLIP: f32 = 6.0;

/// The least room a row keeps for its name and address before its tools give way.
const ROW_TEXT_MIN_WIDTH: f32 = 96.0;

/// The narrowest the search is drawn, before zoom.
const SEARCH_MIN_WIDTH: f32 = 160.0;

/// The session picker keeps its header and new-connection command in view
/// even when the list of matching panes has to scroll.
const SESSION_PICKER_WIDTH: f32 = 360.0;
const SESSION_PICKER_FRAME: f32 = 140.0;

/// How wide the toolbar's menus are, before zoom.
const MENU_WIDTH: f32 = 232.0;

/// The shortest height a toolbar menu keeps when the window is cramped, before zoom.
const MENU_MIN_HEIGHT: f32 = 120.0;

/// The width of the filter panel: the five protocols on one line at the default text
/// size.
const FILTER_PANEL_WIDTH: f32 = 380.0;

/// Centered max width for the optional spacious 2–3 column Home grid mode before zoom
/// (wide enough for 3 tiles of `SPACIOUS_GRID_MIN_WIDTH = 420px` plus `16px` gaps and
/// page margins on 4K displays, R2).
const HOME_GRID_MAX_WIDTH: f32 = 1400.0;

/// The widest the welcome's words run before they wrap.
const WELCOME_WORDS_MAX_WIDTH: f32 = 460.0;

/// The widest the welcome's list of other ways to start becomes.
const WELCOME_WAYS_MAX_WIDTH: f32 = 440.0;

/// The hover group scoped to a host's avatar tile so hovering the row keeps the
/// avatar visible and only pointing directly at the tile offers the selection checkbox.
const AVATAR_SELECT_GROUP: &str = "host-avatar-select";

/// A menu of the home page: the toolbar's two and a group's own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum HomeMenu {
    /// The status filter and the sort, under the toolbar's funnel.
    Filter,
    /// Importing and batch tasks, under the toolbar's "⋯".
    More,
    /// Renaming or deleting one group, where the sidebar row was right-pressed.
    Group(GroupPath, Point<Pixels>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FilterRow {
    Protocol,
    Status,
    Sort,
    Clear,
}

fn adjacent_choice<T: Copy + PartialEq>(choices: &[T], current: T, backward: bool) -> T {
    let index = choices
        .iter()
        .position(|choice| *choice == current)
        .unwrap_or(0);
    let step = if backward { choices.len() - 1 } else { 1 };
    choices[(index + step) % choices.len()]
}

/// One saved record in a virtual list. The book is borrowed only when the
/// snapshot is built, so visible rows can be drawn
/// without keeping a connection record or its credentials in the view.
struct SnapshotRow {
    protocol: ProtocolKind,
    /// The host, by identifier.
    id: HostId,
    /// The host's number among the host rows of this list, for its selector.
    number: usize,
    /// The display name.
    name: SharedString,
    /// The letters its tile is drawn with (see [`crate::app::monogram`]).
    monogram: SharedString,
    /// The accent colour the host was given (R1), when any.
    color: Option<TabAccent>,
    /// The full notes of the host, shown on hover (R1), when any.
    notes: Option<SharedString>,
    /// The operating system its tile shows instead, when it is known and shown.
    platform: Option<SharedString>,
    /// What a connection would dial.
    target: SharedString,
    /// The group or tag the search found the record by, when nothing else the row says
    /// answers it.
    found_by: Option<SharedString>,
    /// Whether this window already has a session to it.
    open: bool,
    /// When the book last recorded a connection to it, said relatively ("3 hours ago"),
    /// when it ever did.
    last: Option<SharedString>,
    /// The exact stamp of that connection and how many there were, for the hover.
    last_exact: Option<SharedString>,
    /// Whether the user picked it.
    selected: bool,
    /// Whether the keyboard cursor is on this row.
    cursor: bool,
    /// The focus stops of its commands, when the keyboard cursor is on this row.
    action_focus: Option<[FocusHandle; 3]>,
    /// Whether the menu of its commands is open.
    menu_open: bool,
    /// Whether Enter in the search opens this row.
    enter: bool,
    /// Whether any host is picked, which keeps every checkbox in view: once a
    /// selection has started, picking the next host must not need a hover first.
    selecting: bool,
    /// Whether the host is marked as a favourite (R1).
    favorite: bool,
    /// The chip and its tooltip when the private key file the host names is not on this
    /// computer: a record that came from another machine keeps its path and says so,
    /// rather than failing only once a connection is tried (R9).
    key_missing: Option<(SharedString, SharedString)>,
    /// Warning chip and tooltip when a bound vault key or shared password is missing.
    vault_missing: Option<(SharedString, SharedString)>,
    /// A prompt at connection time is normal and distinct from a broken reference.
    ask_on_connect: bool,
}

/// The open bulk-edit dialog for selected SSH hosts (R1).
pub(super) struct HostBulkEditUi {
    user: Entity<TextField>,
    identity: Entity<TextField>,
    tags: Entity<TextField>,
    interval: Entity<TextField>,
    misses: Entity<TextField>,
    auth: Option<AuthMethodKind>,
    x11: Option<X11Forwarding>,
    error: Option<String>,
}

/// A host row dragged to reorder the saved host list (R1).
#[derive(Clone)]
struct HostDrag {
    id: HostId,
    name: SharedString,
}

/// A sidebar group row dragged to reorder its siblings (R1).
#[derive(Clone)]
struct GroupDrag {
    path: GroupPath,
    label: SharedString,
}

/// What the platform's drag layer draws while a host or group is dragged (R1).
struct HostDragLabel {
    name: SharedString,
}

impl Render for HostDragLabel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = theme::metrics();
        div()
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .rounded(metrics.radius_small())
            .bg(theme::swatch(palette::RAISED))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .elevation(theme::Elevation::Overlay)
            .text_size(metrics.caption_size())
            .child(self.name.clone())
    }
}

/// Stable selector suffix of one bulk-edit auth method (R1).
fn bulk_auth_selector(kind: AuthMethodKind) -> &'static str {
    match kind {
        AuthMethodKind::Auto => "auto",
        AuthMethodKind::Password => "password",
        AuthMethodKind::KeyFile => "key",
        AuthMethodKind::EncryptedKeyFile => "key-passphrase",
        AuthMethodKind::Agent => "agent",
        AuthMethodKind::ManagedKey => "managed-key",
    }
}

/// Stable selector suffix of one bulk-edit X11 choice (R1).
fn bulk_x11_selector(mode: X11Forwarding) -> &'static str {
    match mode {
        X11Forwarding::Off => "off",
        X11Forwarding::Restricted => "restricted",
        X11Forwarding::Trusted => "trusted",
    }
}

/// The group or tag that alone makes a search find a record, so its row can say why it is
/// there. `None` when `shown`, what the row says anyway, holds the phrase too: the name,
/// the address or, for anything but SSH, the protocol.
///
/// The comparison is the list's own (`ConnectionRecord::matches`): the whole phrase,
/// ignoring case. `phrase` is already trimmed and in lower case.
fn found_by(
    phrase: &str,
    shown: &[&str],
    group: Option<String>,
    tags: &[String],
) -> Option<SharedString> {
    let holds = |text: &str| text.to_lowercase().contains(phrase);
    if shown.iter().any(|text| holds(text)) {
        return None;
    }
    group.filter(|group| holds(group)).map_or_else(
        || {
            let tag = tags.iter().find(|tag| holds(tag))?;
            Some(SharedString::from(format!("#{tag}")))
        },
        |group| Some(SharedString::from(group)),
    )
}

/// Compare each dialled hop without retaining the ProxyCommand or its credentials.
/// The fingerprint is private to this process and never used as a history key.
#[derive(Clone, PartialEq, Eq)]
struct SshHop {
    id: HostId,
    address: String,
    port: u16,
    user: String,
    proxy_command_fingerprint: Option<u64>,
}

impl SshHop {
    fn snapshot(host: &HostConfig) -> Self {
        static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        Self {
            id: host.id(),
            address: host.address().to_owned(),
            port: host.port().get(),
            user: host.user().to_owned(),
            proxy_command_fingerprint: host.proxy_command().map(|cmd| HASHER.hash_one(cmd)),
        }
    }
}

/// For SSH the last hop is the destination. For Telnet the last SSH hop
/// opens a channel to the destination. Direct Telnet and desktops have no hops.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ResumeIdentity {
    hops: Vec<SshHop>,
    proxy: Option<ProxyConfig>,
    endpoint: Option<Endpoint>,
}

#[derive(Clone, PartialEq, Eq)]
struct Endpoint {
    address: String,
    port: u16,
    user: Option<String>,
    domain: Option<String>,
}

impl ResumeIdentity {
    pub(super) fn ssh(draft: &ChainDraft) -> Option<Self> {
        let mut hops = Vec::with_capacity(draft.order().len());
        for id in draft.order() {
            let host = draft.host(*id)?;
            hops.push(SshHop::snapshot(host));
        }
        (!hops.is_empty()).then(|| Self {
            hops,
            proxy: draft.proxy().map(|(_, proxy)| proxy.clone()),
            endpoint: None,
        })
    }

    pub(super) fn saved_ssh(host: &HostConfig, book: &HostBook) -> Option<Self> {
        Self::saved_ssh_with_groups(host, book, &shellune_core::GroupBook::new())
    }

    pub(super) fn saved_ssh_with_groups(
        host: &HostConfig,
        book: &HostBook,
        groups: &shellune_core::GroupBook,
    ) -> Option<Self> {
        let effective = shellune_core::resolve_effective_host(
            host,
            groups,
            shellune_core::GlobalHostDefaults::default(),
        );
        let resolved = effective.apply_to(host).unwrap_or_else(|_| host.clone());
        if resolved.jumps().is_empty() {
            return Some(Self {
                hops: vec![SshHop::snapshot(&resolved)],
                proxy: resolved.proxy().cloned(),
                endpoint: None,
            });
        }
        let hosts = jump_hosts_with_groups(resolved.jumps(), book, groups)?;
        Self::ssh(&ChainDraft::prepare_with_groups(&hosts, host, groups))
    }

    pub(super) fn telnet(config: &TelnetConfig, draft: Option<&ChainDraft>) -> Option<Self> {
        let mut route = match draft {
            Some(chain) => Self::ssh(chain)?,
            None if config.jumps().is_empty() => Self {
                hops: Vec::new(),
                proxy: config.proxy().cloned(),
                endpoint: None,
            },
            None => return None,
        };
        route.endpoint = Some(Endpoint {
            address: config.address().to_owned(),
            port: config.port().get(),
            user: config.user().map(str::to_owned),
            domain: None,
        });
        Some(route)
    }

    pub(super) fn desktop(target: &crate::app::desktop::DesktopTarget) -> Self {
        Self {
            hops: Vec::new(),
            proxy: target.proxy().cloned(),
            endpoint: Some(Endpoint {
                address: target.address().to_owned(),
                port: target.port(),
                user: target.user().map(str::to_owned),
                domain: target.domain().map(str::to_owned),
            }),
        }
    }

    fn saved(
        record: &ConnectionRecord,
        book: &HostBook,
        groups: &shellune_core::GroupBook,
    ) -> Option<Self> {
        match record {
            ConnectionRecord::Ssh(host) => Self::saved_ssh_with_groups(host, book, groups),
            ConnectionRecord::Telnet(config) if !config.jumps().is_empty() => {
                // Telnet prepends its jumps to the last hop's own list, and can
                // override the proxy. Resolve the same copy the dialler uses.
                let hosts = jump_hosts_with_groups(config.jumps(), book, groups)?;
                let (hosts, last) = crate::app::telnet::jump_chain(config, &hosts)?;
                let target = hosts.iter().find(|host| host.id() == last)?;
                Self::telnet(
                    config,
                    Some(&ChainDraft::prepare_with_groups(&hosts, target, groups)),
                )
            }
            ConnectionRecord::Telnet(config) => Self::telnet(config, None),
            ConnectionRecord::Rdp(_) | ConnectionRecord::Vnc(_) => {
                crate::app::desktop::DesktopTarget::of_record(record)
                    .as_ref()
                    .map(Self::desktop)
            }
            ConnectionRecord::Serial(_) => None,
        }
    }

    fn matches(
        &self,
        record: &ConnectionRecord,
        book: &HostBook,
        groups: &shellune_core::GroupBook,
    ) -> bool {
        !matches!(record, ConnectionRecord::Rdp(config) if config.user().is_none())
            && Self::saved(record, book, groups).as_ref() == Some(self)
    }

    pub(super) fn has_ssh_hops(&self) -> bool {
        !self.hops.is_empty()
    }

    pub(super) fn has_proxy_command(&self) -> bool {
        self.hops
            .iter()
            .any(|hop| hop.proxy_command_fingerprint.is_some())
    }

    pub(super) fn target(&self, locale: copy::Locale) -> String {
        self.identify_proxy_host(self.label(copy::ux_for(locale).palette_host_proxy_command))
    }

    /// A redacted command can leave multiple networks with the same public
    /// endpoint. Show the saved host's short ID before the part that may clip.
    fn identify_proxy_host(&self, text: String) -> String {
        if self.has_proxy_command()
            && let Some(host) = self.hops.last()
        {
            format!("#{} · {text}", &host.id.to_string()[..8])
        } else {
            text
        }
    }

    /// A history entry survives a language switch. Keep the protocol name
    /// stable here, and leave the private command and its arguments out.
    pub(super) fn log_target(&self) -> String {
        self.label("ProxyCommand")
    }

    fn label(&self, proxy_command: &str) -> String {
        let mut parts = Vec::new();
        if let Some(proxy) = &self.proxy {
            // Don't display URI credentials pasted into a proxy host field.
            let host = proxy.host();
            let endpoint = if host.contains(['@', '/', '?', '#']) {
                "…".to_owned()
            } else {
                proxy.endpoint()
            };
            let login = proxy
                .user()
                .filter(|name| !name.contains([':', '@']))
                .map(|user| format!("{user}@"))
                .unwrap_or_default();
            parts.push(format!("{} {login}{endpoint}", proxy.kind().label()));
        }
        if self.has_proxy_command() {
            parts.push(proxy_command.to_owned());
        }
        for hop in &self.hops {
            parts.push(format!(
                "{}@{}",
                hop.user,
                socket_label(&hop.address, hop.port)
            ));
        }
        if let Some(endpoint) = &self.endpoint {
            let socket = socket_label(&endpoint.address, endpoint.port);
            parts.push(match (&endpoint.domain, &endpoint.user) {
                (Some(domain), Some(user)) => format!("{domain}\\{user}@{socket}"),
                (Some(domain), None) => format!("{domain}\\…@{socket}"),
                (None, Some(user)) => format!("{user}@{socket}"),
                (None, None) => socket,
            });
        }
        parts.join(" → ")
    }
}

fn socket_label(address: &str, port: u16) -> String {
    if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{port}")
    } else {
        format!("{address}:{port}")
    }
}

/// Only these records are needed by the chain planner. Avoid cloning the
/// entire host book per row or per keystroke in the palette.
fn jump_hosts_with_groups(
    jumps: &[HostId],
    book: &HostBook,
    groups: &shellune_core::GroupBook,
) -> Option<Vec<HostConfig>> {
    let mut pending = jumps.to_vec();
    let mut seen = std::collections::HashSet::new();
    let mut hosts = Vec::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            let host = book.host(id)?;
            pending.extend_from_slice(&shellune_core::effective_jumps(host, groups));
            hosts.push(host.clone());
        }
    }
    Some(hosts)
}

impl ShelluneView {
    /// The public route the saved record would take if connected now.
    pub(crate) fn saved_target(&self, id: HostId) -> Option<String> {
        self.book
            .connection(id)
            .map(|record| self.record_target(&record))
    }

    /// Keep the route in the UI. Copy only the endpoint the user can
    /// paste into the search box or a quick connection.
    pub(super) fn copy_host_address(
        &self,
        id: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(record) = self.book.connection(id) else {
            return false;
        };
        let address = match &record {
            ConnectionRecord::Ssh(host) => ssh_address(host),
            _ => record.target(),
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(address));
        window.dispatch_action(Box::new(crate::app::actions::ShowCopied), cx);
        true
    }

    pub(super) fn saved_ssh_target(&self, host: &HostConfig) -> String {
        let effective = shellune_core::resolve_effective_host(
            host,
            &self.groups,
            shellune_core::GlobalHostDefaults::default(),
        );
        if effective.jumps.is_empty()
            && effective.proxy.is_none()
            && effective.proxy_command.is_none()
        {
            if let Ok(resolved) = effective.apply_to(host) {
                return ssh_address(&resolved);
            }
            return ssh_address(host);
        }
        ResumeIdentity::saved_ssh_with_groups(host, &self.book, &self.groups)
            .map(|route| route.target(self.workspace.locale()))
            .unwrap_or_else(|| format!("? → {}", host.target()))
    }

    /// Name-only controls need the same cue as the full route.
    pub(super) fn saved_ssh_name(&self, host: &HostConfig) -> String {
        let name = host.name().to_owned();
        let effective = shellune_core::resolve_effective_host(
            host,
            &self.groups,
            shellune_core::GlobalHostDefaults::default(),
        );
        if (!effective.jumps.is_empty() || effective.proxy_command.is_some())
            && let Some(route) =
                ResumeIdentity::saved_ssh_with_groups(host, &self.book, &self.groups)
        {
            return route.identify_proxy_host(name);
        }
        name
    }

    pub(super) fn record_target(&self, record: &ConnectionRecord) -> String {
        match record {
            ConnectionRecord::Ssh(host) => self.saved_ssh_target(host),
            ConnectionRecord::Serial(config) => config.target(),
            _ => ResumeIdentity::saved(record, &self.book, &self.groups)
                .map(|route| route.target(self.workspace.locale()))
                .unwrap_or_else(|| format!("? → {}", record.target())),
        }
    }

    /// The session that a saved SSH action would actually use. Shell-less
    /// connections have a transport but no pane. Only the dial that started
    /// an opaque ProxyCommand may use it, never another host action.
    pub(super) fn current_ssh_route(
        &self,
        id: HostId,
        session: &Session,
    ) -> Option<&ResumeIdentity> {
        if !matches!(session.kind(), SessionKind::Remote { host } if *host == id)
            || !matches!(session.state(), SessionState::Connected)
        {
            return None;
        }
        let identity = self
            .panes
            .iter()
            .find(|pane| pane.tag == session.tag())
            .and_then(|pane| pane.resume.as_ref())
            .or_else(|| self.forward_carriers.get(&session.id())?.resume.as_ref())?;
        let saved =
            ResumeIdentity::saved_ssh_with_groups(self.book.host(id)?, &self.book, &self.groups)?;
        (identity == &saved).then_some(identity)
    }

    pub(super) fn reusable_ssh(&self, id: HostId, session: &Session) -> bool {
        self.current_ssh_route(id, session)
            .is_some_and(|route| !route.has_proxy_command())
    }

    /// Switching to a live pane starts no new work on the connection. An
    /// unchanged ProxyCommand may be resumed here even though reusable_ssh
    /// excludes that transport from new file and forwarding requests.
    fn matches_saved_target(&self, id: HostId, session: &Session) -> bool {
        let host = match session.kind() {
            SessionKind::Local { .. } => return false,
            SessionKind::Remote { host }
            | SessionKind::Rdp { host }
            | SessionKind::Vnc { host }
            | SessionKind::Serial { host }
            | SessionKind::Telnet { host } => *host,
        };
        if host != id || !matches!(session.state(), SessionState::Connected) {
            return false;
        }
        let Some(pane) = self.panes.iter().find(|open| open.tag == session.tag()) else {
            return false;
        };
        self.book.connection(id).is_some_and(|record| {
            session.kind().protocol() == Some(record.protocol())
                && match &record {
                    ConnectionRecord::Ssh(_)
                    | ConnectionRecord::Rdp(_)
                    | ConnectionRecord::Telnet(_)
                    | ConnectionRecord::Vnc(_) => pane.resume.as_ref().is_some_and(|identity| {
                        identity.matches(&record, &self.book, &self.groups)
                    }),
                    ConnectionRecord::Serial(config) => pane.target == config.target(),
                }
        })
    }

    /// SSH-only callers such as batch commands must not include other protocols.
    pub(super) fn host_is_open(&self, id: HostId) -> bool {
        self.workspace.sessions().items().iter().any(|session| {
            matches!(session.kind(), SessionKind::Remote { .. })
                && self.matches_saved_target(id, session)
        })
    }

    pub(crate) fn record_is_open(&self, id: HostId) -> bool {
        self.workspace
            .sessions()
            .items()
            .iter()
            .any(|session| self.matches_saved_target(id, session))
    }

    fn is_host_session(&self, host_id: HostId, id: SessionId) -> bool {
        self.workspace.session(id).is_some_and(|session| {
            self.matches_saved_target(host_id, session) || self.is_reaching(host_id, session)
        })
    }

    /// Whether `session` is still on its way to the saved record `id` as it reads now.
    /// Pressing the record again returns to that attempt instead of dialling twice.
    fn is_reaching(&self, id: HostId, session: &Session) -> bool {
        let host = match session.kind() {
            SessionKind::Local { .. } => return false,
            SessionKind::Remote { host }
            | SessionKind::Rdp { host }
            | SessionKind::Vnc { host }
            | SessionKind::Serial { host }
            | SessionKind::Telnet { host } => *host,
        };
        if host != id
            || !matches!(
                session.state(),
                SessionState::Connecting
                    | SessionState::VerifyingHost
                    | SessionState::Authenticating
            )
        {
            return false;
        }
        let Some(record) = self.book.connection(id) else {
            return false;
        };
        let attempt = self
            .attempts
            .iter()
            .find(|attempt| attempt.id == session.id());
        // A dial made for a tunnel opens no terminal to go back to.
        if attempt.is_some_and(|attempt| attempt.forward_only) {
            return false;
        }
        let route = match attempt {
            Some(attempt) => attempt.resume.as_ref(),
            None => self
                .panes
                .iter()
                .find(|open| open.tag == session.tag())
                .and_then(|open| open.resume.as_ref()),
        };
        match (route, attempt) {
            (Some(route), _) => {
                ResumeIdentity::saved(&record, &self.book, &self.groups).as_ref() == Some(route)
            }
            (None, Some(attempt)) => self.book.host(id) == Some(&attempt.target),
            (None, None) => true,
        }
    }

    /// Default activation, shared by the keyboard, the row and its action.
    /// The host menu's Connect action always opens another connection.
    pub(super) fn open_home_record(
        &mut self,
        id: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.point_at_host(id, cx);
        let in_use = self
            .workspace
            .sessions()
            .items()
            .iter()
            .any(|session| self.is_host_session(id, session.id()));
        if !in_use {
            self.connect_saved_connection(id, cx);
            return;
        }
        let labels = copy::redesign_ux::redesign_ux_for(self.workspace.locale());
        let mut panes = Vec::new();
        for (tab_index, tab) in self.workspace.layout().tabs().iter().enumerate() {
            for (pane_index, session) in tab.session_ids().into_iter().enumerate() {
                if !self.is_host_session(id, session) {
                    continue;
                }
                let name = self.tab_label(session).0;
                let mut position = format!("{} {}", labels.host_tab, tab_index + 1);
                if tab.pane_count() > 1 {
                    position.push_str(&format!(" · {} {}", labels.host_pane, pane_index + 1));
                }
                panes.push((session, format!("{position}   {name}")));
            }
        }
        match panes.as_slice() {
            [] => {
                self.toast(Tone::Warning, labels.host_session_gone, None, cx);
            }
            [(session, _)] => self.switch_home_session(id, *session, window, cx),
            _ => {
                self.remember_focus(window, cx);
                self.hosts.session_choice = Some(HostSessionChoice {
                    host: id,
                    panes,
                    selected: 0,
                });
                self.split_picker_scroll.scroll_to_item(0);
                window.focus(&self.split_picker_focus);
                cx.notify();
            }
        }
    }

    /// A press on a record's row: it opens the record, unless the press is about
    /// picking (R4).
    ///
    /// A connection is the costly mistake here, so everything that could be a slip is
    /// read as one. While anything is picked a press only picks. Ctrl, Cmd and Shift
    /// only pick, even when the key is let go before the button. The second press of a
    /// double press does nothing, and neither does a press the pointer dragged away.
    fn press_home_record(
        &mut self,
        id: HostId,
        click: &gpui::MouseClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if click.down.click_count.max(click.up.click_count) > 1 {
            return;
        }
        let (down, up) = (click.down.modifiers, click.up.modifiers);
        if down.shift || up.shift {
            self.pick_hosts_through(id, cx);
        } else if [down, up].iter().any(|keys| keys.control || keys.platform)
            || !self.hosts.selected().is_empty()
        {
            self.point_at_host(id, cx);
            self.toggle_host_selection(id, cx);
        } else if (click.up.position - click.down.position).magnitude() > f64::from(PRESS_SLIP) {
            self.point_at_host(id, cx);
        } else {
            self.host_press_opened = true;
            self.open_home_record(id, window, cx);
        }
    }

    /// Picks every record from the keyboard's row to `id`, and `id` alone when no row
    /// holds the cursor.
    fn pick_hosts_through(&mut self, id: HostId, cx: &mut Context<Self>) {
        let shown: Vec<HostId> = self
            .connectable_host_rows()
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        let place = |wanted: HostId| shown.iter().position(|id| *id == wanted);
        let Some(end) = place(id) else {
            return;
        };
        let start = self.hosts_cursor.and_then(place).unwrap_or(end);
        let mut picked = self.hosts.selected().ids();
        picked.extend_from_slice(&shown[start.min(end)..=start.max(end)]);
        self.point_at_host(id, cx);
        self.select_hosts_in_scope(picked, cx);
    }

    /// Spends the rest of a double press on the row that was opened by its first half.
    ///
    /// The first press already put a form, a question or a terminal under the pointer.
    /// The second would land there: on the backdrop that closes the form, or on a
    /// button nobody has read. It is painted before everything else in the window, so
    /// it sees the press first.
    pub(super) fn host_press_guard(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity().downgrade();
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture {
                        return;
                    }
                    let spent = view
                        .update(cx, |view, _| {
                            view.host_press_opened &= event.click_count > 1;
                            view.host_press_opened
                        })
                        .unwrap_or(false);
                    if spent {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// Whether the keyboard is on a command of the cursor's row.
    pub(super) fn host_action_focused(&self, window: &Window) -> bool {
        self.host_action_focus
            .iter()
            .any(|stop| stop.is_focused(window))
    }

    /// Tab from the list goes to the commands of the cursor's row, which show while the
    /// keyboard is on one (ADR-2). Answers whether there was such a row.
    pub(super) fn focus_host_actions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cursor) = self.active_hosts_cursor() else {
            return false;
        };
        if let Some((row, _)) = self
            .connectable_host_rows()
            .into_iter()
            .find(|(_, id)| *id == cursor)
        {
            let item = self.hosts_scroll_index(row);
            self.hosts_scroll
                .scroll_to_item(item, gpui::ScrollStrategy::Top);
        }
        window.focus(&self.host_action_focus[0]);
        cx.notify();
        true
    }

    /// The keys while a command of the cursor's row holds the keyboard. Answers whether
    /// the key was spent; any other key goes back to the list first and is read there.
    pub(super) fn host_action_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let here = self
            .host_action_focus
            .iter()
            .position(|stop| stop.is_focused(window))?;
        let page = self.destination_focus(self.workspace.destination()).clone();
        let modifiers = event.keystroke.modifiers;
        let bare = modifiers.number_of_modifiers() == 0;
        let back = modifiers.shift && modifiers.number_of_modifiers() == 1;
        let next = match event.keystroke.key.as_str() {
            // The focused button runs when the key comes up.
            "enter" | "space" if bare => return Some(false),
            "tab" if bare => self
                .host_action_focus
                .get(here + 1)
                .unwrap_or(&self.home_filter_focus)
                .clone(),
            "tab" if back && here > 0 => self.host_action_focus[here - 1].clone(),
            "tab" if back => page,
            "escape" if bare => page,
            _ => {
                window.focus(&page);
                cx.notify();
                return None;
            }
        };
        window.focus(&next);
        cx.notify();
        Some(true)
    }

    fn switch_home_session(
        &mut self,
        host: HostId,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_host_session(host, session) || self.workspace.tab_of_session(session).is_none()
        {
            let copy = copy::redesign_ux::redesign_ux_for(self.workspace.locale());
            self.toast(Tone::Warning, copy.host_session_gone, None, cx);
        } else if self.pane_for(session).is_none()
            && self.desktop_for(session).is_none()
            && !self.has_session_form(session)
        {
            // Still on its way, with neither a surface nor a form: its tab says how far.
            if !self.drafts_hold_session_switch(session, cx) {
                self.show_terminal_start(session, cx);
            }
        } else {
            self.activate_in(session, window, cx);
        }
    }

    fn dismiss_host_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hosts.session_choice = None;
        self.restore_overlay_focus(window, cx);
        cx.notify();
    }

    fn host_session_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(choice) = self.hosts.session_choice.as_mut() else {
            return;
        };
        let key = event.keystroke.key.as_str();
        match key {
            "up" | "down" | "tab" => {
                let back = key == "up" || (key == "tab" && event.keystroke.modifiers.shift);
                choice.selected = crate::app::palette::step(
                    choice.selected,
                    if back { -1 } else { 1 },
                    choice.panes.len() + 1,
                );
                self.split_picker_scroll
                    .scroll_to_item(choice.selected.min(choice.panes.len() - 1));
                cx.notify();
            }
            "enter" if !event.is_held => {
                let host = choice.host;
                let selected = choice.panes.get(choice.selected).map(|(id, _)| *id);
                self.dismiss_host_sessions(window, cx);
                if let Some(id) = selected {
                    self.switch_home_session(host, id, window, cx);
                } else {
                    self.connect_saved_connection(host, cx);
                }
            }
            "escape" => self.dismiss_host_sessions(window, cx),
            _ => {}
        }
        cx.stop_propagation();
    }

    fn host_session_picker(
        &self,
        choice: &HostSessionChoice,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let labels = copy::redesign_ux::redesign_ux_for(self.workspace.locale());
        let viewport = window.viewport_size();
        let host = choice.host;
        let mut menu = components::menu_card("hosts.sessions", metrics)
            .w(metrics
                .scale(SESSION_PICKER_WIDTH)
                .min(viewport.width - metrics.space(spacing::WIDE)))
            .child(
                div()
                    .p(metrics.space(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(labels.host_sessions),
            );
        let mut options = div()
            .id("hosts.sessions.list")
            .max_h(
                (viewport.height - metrics.scale(SESSION_PICKER_FRAME))
                    .max(metrics.control_height()),
            )
            .overflow_y_scroll();
        for (index, (id, title)) in choice.panes.iter().enumerate() {
            let session = *id;
            let selected = choice.selected == index;
            options = options.child(
                div()
                    .id(("hosts.session", index))
                    .debug_selector(move || format!("hosts.session.{index}"))
                    .child(
                        components::compact_row_frame(
                            if selected {
                                ControlState::Selected
                            } else {
                                ControlState::Resting
                            },
                            false,
                            metrics,
                        )
                        .h(metrics.control_height())
                        .child(components::status_dot(Tone::Positive, metrics))
                        .child(
                            div()
                                .truncate()
                                .min_w_0()
                                .child(components::line_text(title.clone())),
                        ),
                    )
                    .cursor_pointer()
                    .tooltip(components::tooltip(title.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dismiss_host_sessions(window, cx);
                        this.switch_home_session(host, session, window, cx);
                    })),
            );
        }
        menu = menu
            .child(options.track_scroll(&self.split_picker_scroll))
            .child(components::menu_divider(metrics))
            .child(
                components::menu_entry_selected(
                    labels.host_session_new,
                    "hosts.session.new",
                    Some(Icon::Plus),
                    true,
                    false,
                    choice.selected == choice.panes.len(),
                    metrics,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss_host_sessions(window, cx);
                    this.connect_saved_connection(host, cx);
                })),
            );
        super::overlay_layer().child(
            div()
                .id("hosts.sessions.overlay")
                .track_focus(&self.split_picker_focus)
                .on_key_down(cx.listener(Self::host_session_key))
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w(viewport.width)
                .h(viewport.height)
                .child(
                    div()
                        .id("hosts.sessions.dismiss")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                            this.dismiss_host_sessions(window, cx)
                        })),
                )
                .child(menu.occlude()),
        )
    }

    // -----------------------------------------------------------------------
    // The places, the search and the menus
    // -----------------------------------------------------------------------

    /// Whether the unified left sidebar is folded to its icon rail or hidden, with no
    /// overlay standing in for it (R1).
    #[must_use]
    pub fn home_sidebar_folded(&self) -> bool {
        !self.workbench_left_expanded_drawn()
    }

    /// The centered content column cap for the current Home view mode (R2).
    pub(super) fn home_content_max_width(&self) -> f32 {
        if self.hosts_grid_mode() {
            HOME_GRID_MAX_WIDTH
        } else {
            components::PAGE_LIST_MAX_WIDTH
        }
    }

    /// The space remaining for the records after the single unified left sidebar, the
    /// centered reading-width cap, and page margins (R2).
    pub(super) fn home_records_width(&self) -> Pixels {
        let metrics = self.metrics();
        let left_width = self.workbench_left_inline_width();
        let content_width =
            (self.viewport_width - left_width).min(metrics.scale(self.home_content_max_width()));
        (content_width - self.page_margin() * 2.0).max(px(0.0))
    }

    /// The keyboard counts the direct preview first. It wraps independently
    /// above the uniform list, so only saved records contribute to its index.
    ///
    /// An item of the uniform list is a line of [`Self::hosts_columns`] records.
    pub(crate) fn hosts_scroll_index(&self, row_index: usize) -> usize {
        let direct = usize::from(self.home_direct_target().is_some());
        row_index.saturating_sub(direct) / self.hosts_columns()
    }

    /// How many records stand side by side on the page: `1` in the default borderless
    /// minimalist list, or `1..=3` in the optional spacious grid mode (R2).
    pub(super) fn hosts_columns(&self) -> usize {
        if self.hosts_grid_mode() {
            entry_columns(self.home_records_width(), self.metrics())
        } else {
            1
        }
    }

    /// Where the keyboard opens the menu of a record: under its name, or at the edge of the
    /// list when the record was scrolled away.
    pub(super) fn host_menu_position(&self, id: HostId) -> Point<Pixels> {
        let place = self
            .connectable_host_rows()
            .iter()
            .position(|(_, row)| *row == id)
            .unwrap_or(0);
        entry_menu_position(
            &self.hosts_scroll,
            place,
            self.hosts_columns(),
            self.host_row_height(),
            self.metrics(),
        )
    }

    /// The most lines of records one frame was asked to build.
    #[cfg(test)]
    pub(crate) fn hosts_rows_drawn_for_test(&self) -> usize {
        self.hosts_rows_drawn.get()
    }

    /// Enter opens the first match after a search. Do not leave that target
    /// offscreen at a scroll offset inherited from a previous query.
    pub(super) fn reset_host_results(&mut self) {
        self.hosts_cursor = None;
        self.hosts_scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
    }

    /// Formats a secondary-modifier shortcut (`Cmd+<key>` on macOS, `Ctrl+<key>` elsewhere)
    /// using the active keymap's platform formatter.
    pub(super) fn secondary_key_label(&self, key: &str) -> String {
        let platform = self.keymap.platform();
        let stroke = match platform {
            crate::app::Platform::MacOs => format!("cmd-{key}"),
            crate::app::Platform::Windows | crate::app::Platform::Linux => format!("ctrl-{key}"),
        };
        crate::app::keymap::keystroke_label(&stroke, platform)
    }

    /// Shows one place of the sidebar: every record, the favourites, the recent hosts or
    /// one group. The list starts again from its top and the keyboard cursor is dropped,
    /// since the row it was on may not be in the new place.
    pub fn show_home_section(&mut self, section: HomeSection, cx: &mut Context<Self>) {
        self.workbench_left.close_overlay();
        self.security_reset_reveal();
        self.hosts.set_section(&section);
        if let HomeSection::Group(path) = &section {
            self.hosts.set_expanded(path, true);
        }
        self.reset_host_results();
        self.home_menu = None;
        cx.notify();
    }

    /// The address the search reads as, when it reads as one (`user@host[:port]`).
    pub(super) fn home_direct_target(&self) -> Option<QuickTarget> {
        parse_quick_target(self.hosts.search())
    }

    /// Whether the keyboard should reserve the first position above saved records
    /// for the direct connection. A search with no matches has no saved positions.
    pub(super) fn home_direct_row(&self, list: &HostList) -> Option<QuickTarget> {
        self.home_direct_target().filter(|_| !list.is_empty())
    }

    /// The record Enter in the search would open while no row is chosen: the first match
    /// of a typed phrase. It is drawn as such - the keyboard's fill and an Enter keycap -
    /// so the fastest way to a server is never a guess about which one it reaches.
    ///
    /// None while the search is empty (Enter there dials nothing), while it reads as an
    /// address (the "connect to …" row is what Enter means then), and once the arrows
    /// have chosen a row.
    pub(super) fn home_enter_target(&self, list: &HostList) -> Option<HostId> {
        if self.hosts.search().trim().is_empty()
            || self.active_hosts_cursor().is_some()
            || !matches!(
                parse_quick_target_detailed(self.hosts.search()),
                QuickTargetParse::NotQuickTarget
            )
        {
            return None;
        }
        list.rows().iter().find_map(|row| match row {
            HostListRow::Host(host) => self.book.host(host.id).map(|_| host.id),
            HostListRow::Connection(row) => self.book.connection(row.id).map(|_| row.id),
        })
    }

    /// Starts an unsaved connection without changing the current list or its
    /// query. A failed connection leaves the original text available for edits.
    pub(super) fn connect_home_direct(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.home_direct_target() else {
            return false;
        };
        self.connect_quick_target(&target, window, cx);
        cx.notify();
        true
    }

    /// Gives the keyboard to the page's search, with what it holds kept.
    pub(super) fn focus_hosts_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = if self.hosts.section() == HomeSection::Vault {
            self.security_search_focus(cx)
        } else {
            self.hosts_search.read(cx).focus_handle().clone()
        };
        window.focus(&handle);
        cx.notify();
    }

    /// Opens one of the home page's menus, or closes it when it is the one open.
    pub(super) fn toggle_home_menu(&mut self, menu: HomeMenu, cx: &mut Context<Self>) {
        let same = matches!(
            (&self.home_menu, &menu),
            (Some(HomeMenu::Filter), HomeMenu::Filter) | (Some(HomeMenu::More), HomeMenu::More)
        );
        self.dismiss_open_launcher();
        self.host_menu = None;
        self.home_menu = if same { None } else { Some(menu) };
        cx.notify();
    }

    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_narrowed_host_group(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let group = GroupPath::parse("Prod").map_err(|err| format!("{err:?}"))?;
        self.show_home_section(HomeSection::Group(group), cx);
        self.hosts.set_sort(HostSort::Name);
        self.hosts.set_protocol_filter(HostProtocolFilter::Ssh);
        self.hosts.set_status_filter(HostStatusFilter::Recent);
        self.search_hosts("no-such-host", cx);
        Ok(())
    }

    fn host_filters_active(&self) -> bool {
        !self.hosts.search().trim().is_empty()
            || self.hosts.filter().protocol() != HostProtocolFilter::All
            || self.hosts.filter().status() != HostStatusFilter::Any
            || self.hosts.filter().tag().is_some()
    }

    /// The funnel keeps the keyboard while its menu is open. Tab moves between
    /// questions, and the arrows change the focused segmented control.
    fn home_filter_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let mods = stroke.modifiers;
        if mods.control || mods.platform || mods.alt || (mods.shift && key != "tab") {
            return;
        }
        if event.is_held && matches!(key, "enter" | "space") {
            cx.stop_propagation();
            return;
        }
        if self.home_menu != Some(HomeMenu::Filter) {
            match key {
                "enter" | "space" | "down" => {
                    self.home_filter_row = FilterRow::Protocol;
                    self.toggle_home_menu(HomeMenu::Filter, cx);
                }
                "tab" if mods.shift => {
                    self.focus_hosts_list_from_search(window, cx);
                }
                "tab" | "escape" => self.focus_hosts_search(window, cx),
                _ => return,
            }
        } else {
            match key {
                "tab" | "up" | "down" => {
                    let mut rows = vec![FilterRow::Protocol, FilterRow::Status];
                    if self.hosts.section() != HomeSection::Recent {
                        rows.push(FilterRow::Sort);
                    }
                    if self.host_filters_active() {
                        rows.push(FilterRow::Clear);
                    }
                    self.home_filter_row =
                        adjacent_choice(&rows, self.home_filter_row, mods.shift || key == "up");
                }
                "left" | "right" => {
                    let back = key == "left";
                    match self.home_filter_row {
                        FilterRow::Protocol => self.hosts.set_protocol_filter(adjacent_choice(
                            &HostProtocolFilter::ALL,
                            self.hosts.filter().protocol(),
                            back,
                        )),
                        FilterRow::Status => self.hosts.set_status_filter(adjacent_choice(
                            &HostStatusFilter::ALL,
                            self.hosts.filter().status(),
                            back,
                        )),
                        FilterRow::Sort => self.hosts.set_sort(adjacent_choice(
                            &HostSort::ALL,
                            self.hosts.sort(),
                            back,
                        )),
                        FilterRow::Clear => return,
                    }
                    self.reset_host_results();
                }
                "space" | "enter" if self.home_filter_row == FilterRow::Clear => {
                    self.clear_host_narrowing(window, cx)
                }
                "space" | "enter" | "escape" => {
                    self.close_home_menu(cx);
                }
                _ => return,
            }
        }
        cx.notify();
        cx.stop_propagation();
    }

    /// Closes the home page's menu, when one is open.
    pub(super) fn close_home_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let picker_open = self.hosts.session_choice.take().is_some();
        if self.home_menu.take().is_some() || picker_open {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Opens the menu of a sidebar group. Like a host's menu it takes the keyboard, so
    /// no key reaches the search or the list behind it.
    fn open_group_menu(
        &mut self,
        path: GroupPath,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_open_launcher();
        self.host_menu = None;
        self.remember_focus(window, cx);
        self.home_menu = Some(HomeMenu::Group(path, position));
        window.focus(&self.root_focus.clone());
        cx.notify();
    }

    /// Closes the page's menu without a choice: the keyboard goes back to where it was
    /// when a group's menu took it. The other menus never take it.
    pub(super) fn dismiss_home_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let took_keys = matches!(self.home_menu, Some(HomeMenu::Group(..)));
        let closed = self.close_home_menu(cx);
        if took_keys {
            self.restore_overlay_focus(window, cx);
        }
        closed
    }

    /// Opens the bulk-edit dialog for the selected SSH hosts (R1).
    pub(super) fn open_host_bulk_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_ssh = self
            .hosts
            .selected()
            .ids()
            .iter()
            .any(|id| self.book.host(*id).is_some());
        if !has_ssh {
            let ux = copy::ux();
            self.hosts.set_message(ux.hosts_selection_ssh_only, true);
            cx.notify();
            return;
        }
        self.close_home_menu(cx);
        self.host_menu = None;
        self.remember_focus(window, cx);
        let placeholder = copy::ux().hosts_bulk_unchanged;
        let user = cx.new(|cx| TextField::new(placeholder, cx));
        let identity = cx.new(|cx| TextField::new(placeholder, cx));
        let tags = cx.new(|cx| TextField::new(placeholder, cx));
        let interval = cx.new(|cx| TextField::new(placeholder, cx));
        let misses = cx.new(|cx| TextField::new(placeholder, cx));
        let handle = user.read(cx).focus_handle().clone();
        self.host_bulk_edit = Some(HostBulkEditUi {
            user,
            identity,
            tags,
            interval,
            misses,
            auth: None,
            x11: None,
            error: None,
        });
        window.focus(&handle);
        cx.notify();
    }

    /// Opens the bulk-edit dialog for a capture (R1).
    #[cfg(feature = "ui-capture")]
    pub fn capture_host_bulk_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_host_bulk_edit(window, cx);
    }

    /// Whether the bulk-edit dialog is on screen, for a capture (R1).
    #[cfg(feature = "ui-capture")]
    #[must_use]
    pub fn capture_host_bulk_edit_open(&self) -> bool {
        self.host_bulk_edit.is_some()
    }

    /// Closes the bulk-edit dialog without changing any host (R1).
    pub(super) fn close_host_bulk_edit(&mut self, cx: &mut Context<Self>) {
        if self.host_bulk_edit.take().is_some() {
            self.modal_focus_captured = false;
            self.restore_focus_pending = true;
            cx.notify();
        }
    }

    /// Applies the open bulk edit to every selected SSH host and saves (R1).
    pub(super) fn confirm_host_bulk_edit(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = self.host_bulk_edit.as_ref() else {
            return;
        };
        let draft = HostBulkEditDraft {
            user: ui.user.read(cx).text().to_owned(),
            auth: ui.auth,
            identity_file: ui.identity.read(cx).text().to_owned(),
            tags: ui.tags.read(cx).text().to_owned(),
            keepalive_interval: ui.interval.read(cx).text().to_owned(),
            keepalive_misses: ui.misses.read(cx).text().to_owned(),
            x11: ui.x11,
        };
        let edit = match draft.build() {
            Ok(edit) => edit,
            Err(reason) => {
                if let Some(ui) = self.host_bulk_edit.as_mut() {
                    ui.error = Some(reason);
                }
                cx.notify();
                return;
            }
        };
        let ids = self.hosts.selected().ids();
        let (next, changed) = match edit.apply_to_book(&self.book, &ids) {
            Ok(applied) => applied,
            Err(reason) => {
                if let Some(ui) = self.host_bulk_edit.as_mut() {
                    ui.error = Some(reason);
                }
                cx.notify();
                return;
            }
        };
        if changed == 0 {
            let reason = match self.workspace.locale() {
                copy::Locale::English => "No selected host could be changed.".to_owned(),
                copy::Locale::Chinese => "没有可修改的已选主机。".to_owned(),
            };
            if let Some(ui) = self.host_bulk_edit.as_mut() {
                ui.error = Some(reason);
            }
            cx.notify();
            return;
        }
        if let Err(error) = self.write_hosts_file(&next) {
            if let Some(ui) = self.host_bulk_edit.as_mut() {
                ui.error = Some(error.to_string());
            }
            cx.notify();
            return;
        }
        let message = self.strings().hosts_saved;
        self.adopt_written_hosts(next, message, false, cx);
        self.host_bulk_edit = None;
        self.modal_focus_captured = false;
        self.restore_focus_pending = true;
        self.hosts.set_message(message, false);
        cx.notify();
    }

    /// Opens the given saved hosts, one tab each (R1).
    fn open_saved_hosts_in_tabs(&mut self, hosts: Vec<HostConfig>, cx: &mut Context<Self>) {
        if hosts.is_empty() {
            return;
        }
        let count = hosts.len();
        for host in &hosts {
            self.open_remote_duplicate(host, false, cx);
        }
        let message = copy::fill(
            copy::ux().hosts_opened_count,
            &[("count", &count.to_string())],
        );
        self.hosts.set_message(message, false);
        cx.notify();
    }

    /// Connects every selected SSH host in its own tab (R1).
    pub(super) fn connect_selected_hosts(&mut self, cx: &mut Context<Self>) {
        let hosts: Vec<HostConfig> = self
            .hosts
            .selected()
            .ids()
            .into_iter()
            .filter_map(|id| self.book.host(id).cloned())
            .collect();
        if hosts.is_empty() {
            let ux = copy::ux();
            self.hosts.set_message(ux.hosts_selection_ssh_only, true);
            cx.notify();
            return;
        }
        self.close_home_menu(cx);
        self.host_menu = None;
        self.hosts.clear_selection();
        self.open_saved_hosts_in_tabs(hosts, cx);
    }

    /// Opens every host under `path` in its own tab (R1).
    pub(super) fn open_group_hosts(&mut self, path: &GroupPath, cx: &mut Context<Self>) {
        self.close_home_menu(cx);
        let ids = self.book.hosts_under_group(path);
        let hosts: Vec<HostConfig> = ids
            .into_iter()
            .filter_map(|id| self.book.host(id).cloned())
            .collect();
        self.open_saved_hosts_in_tabs(hosts, cx);
    }

    /// Expands or collapses a group and every subgroup under it (R1).
    pub(super) fn set_group_branch_expanded(
        &mut self,
        path: &GroupPath,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        let paths: Vec<GroupPath> = std::iter::once(path.clone())
            .chain(self.groups.descendants(path).into_iter().cloned())
            .collect();
        for saved in paths {
            self.hosts.set_expanded(&saved, expanded);
        }
        cx.notify();
    }

    /// Moves one saved host before or after `to` by the drag direction (R1).
    pub(super) fn reorder_host_before(&mut self, from: HostId, to: HostId, cx: &mut Context<Self>) {
        if from == to {
            return;
        }
        let ids: Vec<HostId> = self.book.hosts().iter().map(HostConfig::id).collect();
        let Some(from_index) = ids.iter().position(|id| *id == from) else {
            return;
        };
        let Some(to_index) = ids.iter().position(|id| *id == to) else {
            return;
        };
        let mut order = ids;
        order.remove(from_index);
        let Some(target) = order.iter().position(|id| *id == to) else {
            return;
        };
        let insert = if from_index < to_index {
            target + 1
        } else {
            target
        };
        order.insert(insert, from);
        let mut next = self.book.clone();
        if next.reorder_hosts(&order).is_err() {
            return;
        }
        if let Err(error) = self.write_hosts_file(&next) {
            self.hosts.set_message(error.to_string(), true);
            cx.notify();
            return;
        }
        self.adopt_written_hosts(next, "", false, cx);
        cx.notify();
    }

    /// Moves a sidebar group among its siblings by the drag direction (R1).
    pub(super) fn reorder_group_before(
        &mut self,
        from: &GroupPath,
        to: &GroupPath,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        let parent = from.parent();
        if to.parent() != parent {
            return;
        }
        // Groups named only by hosts are drawn too; materialize them into the tree
        // before reordering so a drag of such a group is saved like any other (R1).
        let mut tree = self.groups.clone();
        for path in crate::app::hosts::drawn_paths(&self.book, &self.groups) {
            if !tree.contains(&path) {
                let _ = tree.insert(&path);
            }
        }
        let mut children: Vec<GroupPath> = tree
            .children(parent.as_ref())
            .into_iter()
            .cloned()
            .collect();
        let Some(from_index) = children.iter().position(|path| path == from) else {
            return;
        };
        let Some(to_index) = children.iter().position(|path| path == to) else {
            return;
        };
        children.remove(from_index);
        let Some(target) = children.iter().position(|path| path == to) else {
            return;
        };
        let insert = if from_index < to_index {
            target + 1
        } else {
            target
        };
        children.insert(insert, from.clone());
        let writer = self.group_writer();
        let outcome =
            writer
                .service
                .reorder_group_children(&self.groups, parent.as_ref(), &children);
        self.finish_group_write(writer);
        match outcome {
            Ok(groups) => {
                self.groups = groups;
                self.note_data_changed(cx);
                cx.notify();
            }
            Err(error) => {
                self.hosts.set_message(error.to_string(), true);
                cx.notify();
            }
        }
    }

    /// The bulk-edit dialog over the home page (R1).
    pub(super) fn host_bulk_edit_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let editor = self.host_bulk_edit.as_ref()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let title = copy::fill(
            ux.hosts_bulk_title,
            &[("count", &self.hosts.selected_count().to_string())],
        );
        let (header, _subtitle) =
            self.modal_header(title, None, "hosts.bulk.close", cx, |this, cx| {
                this.close_host_bulk_edit(cx);
            });
        let field = |label: &'static str, selector: &'static str, entity: Entity<TextField>| {
            components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
                .child(components::form_label(label, metrics))
                .child(
                    div()
                        .relative()
                        .debug_selector(move || selector.to_owned())
                        .child(entity),
                )
        };
        let mut auth_choices = components::segmented_lines(metrics)
            .debug_selector(|| "hosts.bulk.auth".to_owned())
            .child(
                components::segment(ux.hosts_bulk_unchanged, editor.auth.is_none(), metrics)
                    .id("hosts.bulk.auth.unchanged")
                    .debug_selector(|| "hosts.bulk.auth.unchanged".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ui) = this.host_bulk_edit.as_mut() {
                            ui.auth = None;
                            cx.notify();
                        }
                    })),
            );
        for method in MethodChoice::ALL {
            let kind = method.kind();
            let chosen = editor.auth == Some(kind);
            let selector = format!("hosts.bulk.auth.{}", bulk_auth_selector(kind));
            let label = method.label(strings);
            auth_choices = auth_choices.child(
                components::segment(label, chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ui) = this.host_bulk_edit.as_mut() {
                            ui.auth = Some(kind);
                            cx.notify();
                        }
                    })),
            );
        }
        let mut x11_choices = components::segmented_lines(metrics)
            .debug_selector(|| "hosts.bulk.x11".to_owned())
            .child(
                components::segment(ux.hosts_bulk_unchanged, editor.x11.is_none(), metrics)
                    .id("hosts.bulk.x11.unchanged")
                    .debug_selector(|| "hosts.bulk.x11.unchanged".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(ui) = this.host_bulk_edit.as_mut() {
                            ui.x11 = None;
                            cx.notify();
                        }
                    })),
            );
        for (mode, label) in [
            (X11Forwarding::Off, strings.x11_off_label),
            (X11Forwarding::Restricted, strings.x11_restricted_label),
            (X11Forwarding::Trusted, strings.x11_trusted_label),
        ] {
            let chosen = editor.x11 == Some(mode);
            let selector = format!("hosts.bulk.x11.{}", bulk_x11_selector(mode));
            x11_choices = x11_choices.child(
                components::segment(label, chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(ui) = this.host_bulk_edit.as_mut() {
                            ui.x11 = Some(mode);
                            cx.notify();
                        }
                    })),
            );
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .debug_selector(|| "hosts.bulk.dialog".to_owned())
            .child(
                components::form_row(metrics)
                    .child(field(
                        strings.host_field_user,
                        "hosts.bulk.user",
                        editor.user.clone(),
                    ))
                    .child(field(
                        strings.host_field_identity,
                        "hosts.bulk.identity",
                        editor.identity.clone(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(metrics.space(spacing::HALF))
                    .child(components::form_label(strings.host_auth_title, metrics))
                    .child(auth_choices),
            )
            .child(field(
                ops.host_tags_label,
                "hosts.bulk.tags",
                editor.tags.clone(),
            ))
            .child(
                components::form_row(metrics)
                    .child(field(
                        ux.settings_keepalive_interval,
                        "hosts.bulk.keepalive",
                        editor.interval.clone(),
                    ))
                    .child(field(
                        ux.settings_keepalive_misses,
                        "hosts.bulk.misses",
                        editor.misses.clone(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(metrics.space(spacing::HALF))
                    .child(components::form_label(strings.x11_label, metrics))
                    .child(x11_choices),
            );
        if let Some(error) = &editor.error {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "hosts.bulk.error".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(error.clone())),
            );
        }
        let footer = components::modal_footer(metrics)
            .child(
                components::dialog_button(strings.host_cancel, Variant::Soft, metrics)
                    .h(metrics.control_height())
                    .id("hosts.bulk.cancel")
                    .debug_selector(|| "hosts.bulk.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_host_bulk_edit(cx);
                    })),
            )
            .child(
                components::dialog_button(strings.host_save, Variant::Primary, metrics)
                    .h(metrics.control_height())
                    .id("hosts.bulk.apply")
                    .debug_selector(|| "hosts.bulk.apply".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.confirm_host_bulk_edit(cx);
                    })),
            );
        Some(self.modal(
            window,
            "hosts.bulk.modal",
            520.0,
            ModalContent {
                header,
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer),
            },
        ))
    }

    /// The title of the page: the name of the place the list shows.
    fn home_title(&self) -> String {
        let strings = self.strings();
        match self.hosts.section() {
            HomeSection::All => strings.hosts_view_all.to_owned(),
            HomeSection::Favorites => copy::ux().home_favorites_section.to_owned(),
            HomeSection::Recent => strings.hosts_view_recent.to_owned(),
            HomeSection::Vault => copy::security_for(self.workspace.locale())
                .vault_nav_title
                .to_owned(),
            HomeSection::Group(path) => path.to_canonical(),
        }
    }

    // -----------------------------------------------------------------------
    // The page
    // -----------------------------------------------------------------------

    /// The home page (ADR-3): the sidebar of places on the left, and the toolbar with the
    /// one search over the one list on the right.
    ///
    /// A host file that is still being read or could not be read is a state card with
    /// its reason and a retry, because "no hosts" and "the file is broken" are different
    /// answers; every other state is the sidebar and the list, a first run included,
    /// whose list is the welcome.
    pub(super) fn home_page(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let state = self.workspace.state(Destination::Hosts);
        // The page holds the keyboard of whichever destination shows it, so the
        // shortcuts keep working after a click on the page or a page switch.
        let page = div()
            .id("content.scroll")
            .debug_selector(|| "content".to_owned())
            // The page's own keys are bound in its context, so they are resolved before
            // a window-wide binding of the same keys (macOS's Cmd+N for a new window).
            .key_context(crate::app::keymap::HOSTS_KEY_CONTEXT)
            .on_action(
                cx.listener(|this, _: &crate::app::keymap::HostsPageNew, window, cx| {
                    this.hosts_page_new_key(window, cx);
                }),
            )
            .track_focus(self.destination_focus(self.workspace.destination()))
            .capture_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, window, cx| {
                // The Enter that chose the vault in the settings search comes up here.
                if this.settings_nav.take_search_enter_release() && event.keystroke.key == "enter" {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            // The navigation uses the same surface as the tab strip.
            .bg(theme::swatch(palette::CHROME));
        if matches!(state, SectionState::Loading | SectionState::Failed) {
            let (page, card) = if state == SectionState::Failed {
                (
                    page.tab_group()
                        .on_key_down(cx.listener(Self::host_recovery_key)),
                    self.host_recovery_card(cx),
                )
            } else {
                (page, self.section_card(Destination::Hosts, state))
            };
            return page.flex_col().overflow_y_scroll().child(
                div()
                    .debug_selector(|| "home".to_owned())
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(metrics.space(spacing::SNUG))
                    .p(metrics.space(spacing::LOOSE))
                    .children(
                        self.local_error
                            .as_ref()
                            .map(|reason| self.notice_line(reason.clone(), Tone::Danger)),
                    )
                    .child(card),
            );
        }
        let list = self
            .hosts
            .list(&self.book, &self.groups, &|id| self.record_is_open(id));
        let main = if self.hosts.section() == HomeSection::Vault {
            self.home_vault_main(window, cx)
        } else {
            self.home_main(&list, window, cx)
        };
        // Home content card sits directly beside the single unified left workbench sidebar
        // (eliminating double-sidebar stacking, R2).
        page.flex_row()
            .child(self.home_entrance(self.home_card(main), "startup.page.list", 1))
    }

    /// One continuous ground from the search field to the last row, matching
    /// AI, Runbooks, Monitor, and Settings framing (R1).
    fn home_card(&self, main: Stateful<Div>) -> Div {
        super::workspace_page(main, Some("home.card"))
    }

    /// The hosts page's categories in the sidebar: All, Favorites, Recent, the vault and the
    /// tree of groups (R1).
    pub(super) fn home_sidebar_body(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let section = self.hosts.section();

        let mut bar = div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_h_0()
            .gap(metrics.space(spacing::HALF))
            .px(metrics.space(spacing::TIGHT));

        let ring = theme::swatch(palette::FOCUS_RING);
        let keyboard_ring = self.sidebar_keyboard_focus;
        let places = [
            (0usize, HomeSection::All, Icon::Grid, strings.hosts_view_all),
            (
                1usize,
                HomeSection::Favorites,
                Icon::Star,
                ux.home_favorites_section,
            ),
            (
                2usize,
                HomeSection::Recent,
                Icon::Clock,
                strings.hosts_view_recent,
            ),
        ];
        for (slot, place, icon, label) in places {
            let chosen = section == place;
            let selector = place.debug_selector();
            let focus = self.sidebar_place_focus[slot].clone();
            let focus_click = focus.clone();
            let item = components::sidebar_item(icon, label, chosen, metrics);
            bar = bar.child(
                item.id(selector)
                    .debug_selector(move || selector.to_owned())
                    .track_focus(&focus)
                    .border_1()
                    .border_color(theme::clear())
                    .when(keyboard_ring, |item| {
                        item.focus(move |style| style.border_color(ring))
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.sidebar_keyboard_focus = false;
                        window.focus(&focus_click);
                        this.show_home_section(place.clone(), cx);
                    })),
            );
        }

        // The vault, which has no other page (R3).
        let security = copy::security_for(self.workspace.locale());
        let vault_chosen = section == HomeSection::Vault;
        let vault_locked = self.vault_locked();
        let vault_focus = self.sidebar_place_focus[3].clone();
        let vault_focus_click = vault_focus.clone();
        let vault_icon = if vault_locked { Icon::Lock } else { Icon::Key };
        let vault_item = if vault_locked {
            components::sidebar_item_status(
                vault_icon,
                security.vault_nav_title,
                security.vault_locked_badge,
                vault_chosen,
                metrics,
            )
        } else {
            components::sidebar_item(vault_icon, security.vault_nav_title, vault_chosen, metrics)
        };
        bar = bar.child(
            vault_item
                .id("hosts.view.vault")
                .debug_selector(|| "hosts.view.vault".to_owned())
                .track_focus(&vault_focus)
                .border_1()
                .border_color(theme::clear())
                .when(keyboard_ring, |item| {
                    item.focus(move |style| style.border_color(ring))
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.sidebar_keyboard_focus = false;
                    window.focus(&vault_focus_click);
                    this.show_home_section(HomeSection::Vault, cx);
                })),
        );

        // The empty stand-in used after a read failure says nothing about
        // the saved groups.
        if self.hosts_load_blocked() {
            bar
        } else {
            bar.child(
                self.home_group_tree(&section, window, cx)
                    .pt(metrics.space(spacing::TIGHT)),
            )
        }
    }

    /// The groups of the sidebar: heading with "+", independent group locator, and a
    /// virtualized `uniform_list` tree with O(1) focus (R9, R10, ADR-6).
    fn home_group_tree(
        &self,
        section: &HomeSection,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let heading = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .pl(metrics.space(spacing::TIGHT))
            .child(components::section_label(ux.hosts_groups_title, metrics))
            .child(
                components::icon_only_button(Icon::Plus, metrics)
                    .id("hosts.group.new")
                    .debug_selector(|| "hosts.group.new".to_owned())
                    .tooltip(components::tooltip(ux.hosts_group_new))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.home_menu = None;
                        this.open_group_dialog(GroupAction::Create, window, cx);
                    })),
            );

        // The locator is for finding one group among many. With a handful of groups it is
        // a box that costs a row and an outline above a list that fits on screen, so it
        // appears once there are enough groups to look through, and stays while it is in
        // use: it holds a query, or the keyboard is in it.
        let locator_needed = !self.hosts.group_query().trim().is_empty()
            || self.group_search.read(cx).focus_handle().is_focused(window)
            || crate::app::hosts::drawn_paths(&self.book, &self.groups).len() >= GROUP_LOCATOR_FROM;
        let locator = locator_needed.then(|| {
            div()
                .flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .debug_selector(|| "hosts.groups.search".to_owned())
                .child(self.group_search.clone())
        });

        let rows = self.sidebar_group_rows();
        let group_query_active = !self.hosts.group_query().trim().is_empty();
        let host_narrowing = !self.hosts.search().trim().is_empty()
            || self.hosts.filter().status() != HostStatusFilter::Any
            || self.hosts.filter().protocol() != HostProtocolFilter::All
            || self.hosts.filter().tag().is_some();

        let list_area = if rows.is_empty() {
            let mut empty_box = div()
                .id("hosts.groups.scroll")
                .debug_selector(|| "hosts.groups".to_owned())
                .track_focus(&self.group_list_focus)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(metrics.space(spacing::HALF));
            if group_query_active {
                empty_box = empty_box.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(metrics.space(spacing::HALF))
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .debug_selector(|| "hosts.groups.nomatch".to_owned())
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(ux.hosts_group_no_match),
                        )
                        .child(
                            components::compact_button(
                                ux.hosts_group_search_clear,
                                Variant::Ghost,
                                metrics,
                            )
                            .id("hosts.groups.nomatch.clear")
                            .debug_selector(|| "hosts.groups.nomatch.clear".to_owned())
                            .on_click(cx.listener(
                                |this, _event, window, cx| {
                                    this.clear_group_query(window, cx);
                                },
                            )),
                        ),
                );
            } else if !host_narrowing {
                empty_box = empty_box.child(
                    div()
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "hosts.groups.empty".to_owned())
                        .child(ux.hosts_group_empty),
                );
            }
            empty_box
        } else {
            let rows_rc = Rc::new(rows);
            let count = rows_rc.len();
            let weak = cx.entity().downgrade();
            let section_clone = section.clone();
            let list_focused = self.sidebar_keyboard_focus
                && (self.group_list_focus.is_focused(window)
                    || self.group_more_focus.is_focused(window)
                    || self.group_search.read(cx).focus_handle().is_focused(window));
            let focused_path = self.focused_group_path.clone();
            let more_focus = self.group_more_focus.clone();
            let menu_path = match &self.home_menu {
                Some(HomeMenu::Group(path, _)) => Some(path.clone()),
                _ => None,
            };
            let drawn = self.group_rows_drawn.clone();
            let row_height = metrics.control_height() + metrics.space(spacing::HALF);
            let reserve_chevron = rows_rc.iter().any(|row| row.has_children);
            let group_query_text =
                SharedString::from(if !self.hosts.group_query().trim().is_empty() {
                    self.hosts.group_query().trim().to_owned()
                } else {
                    self.hosts.search().trim().to_owned()
                });
            let vlist = uniform_list("hosts.groups.list", count, move |range, _window, _cx| {
                drawn.set(drawn.get().max(range.len()));
                let mut items: Vec<AnyElement> = Vec::with_capacity(range.len());
                for index in range {
                    let row = &rows_rc[index];
                    let is_focused = list_focused && focused_path.as_ref() == Some(&row.path);
                    items.push(
                        group_tree_row_element(
                            row,
                            index,
                            &section_clone,
                            is_focused.then_some(&more_focus),
                            menu_path.as_ref() == Some(&row.path),
                            GroupRowLayout {
                                height: row_height,
                                reserve_chevron,
                            },
                            group_query_text.as_ref(),
                            &weak,
                            metrics,
                        )
                        .into_any_element(),
                    );
                }
                items
            })
            .track_scroll(self.group_scroll.clone())
            .flex_1()
            .h_full()
            .w_full()
            .min_h_0()
            .debug_selector(|| "hosts.groups.list".to_owned());

            div()
                .id("hosts.groups.scroll")
                .debug_selector(|| "hosts.groups".to_owned())
                .track_focus(&self.group_list_focus)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(vlist)
                .child(crate::app::scrollbar::for_list(
                    "hosts.groups.scrollbar",
                    &self.group_scroll,
                ))
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(metrics.space(spacing::HALF))
            .child(heading)
            .children(locator)
            .child(list_area)
    }

    /// The virtualized sidebar group rows (R9, R10).
    pub(super) fn sidebar_group_rows(&self) -> Vec<SidebarGroupRow> {
        self.hosts
            .sidebar_group_rows(&self.book, &self.groups, &|id| self.record_is_open(id))
    }

    /// Migrates `focused_group_path` after a group rename/delete/reload so it always
    /// points at a visible group (or `None` when no group is visible) (R10).
    pub(super) fn migrate_group_focus_after_change(&mut self, previous_index: Option<usize>) {
        let drawn = self.drawn_group_paths();
        if let Some(current) = &self.focused_group_path {
            if let Some(idx) = drawn.iter().position(|path| path == current) {
                self.group_scroll
                    .scroll_to_item(idx, gpui::ScrollStrategy::Center);
                return;
            }
            let next = previous_index
                .and_then(|idx| drawn.get(idx))
                .or_else(|| drawn.last())
                .cloned();
            self.focused_group_path = next.clone();
            if let Some(target) = next
                && let Some(idx) = drawn.iter().position(|path| *path == target)
            {
                self.group_scroll
                    .scroll_to_item(idx, gpui::ScrollStrategy::Center);
            }
        }
    }

    /// Keeps `focused_group_path` aligned with the visible rows when `group_query` changes.
    pub(super) fn sync_focused_group_after_query(&mut self) {
        let drawn = self.drawn_group_paths();
        if drawn.is_empty() {
            self.focused_group_path = None;
            return;
        }
        let still_visible = self
            .focused_group_path
            .as_ref()
            .is_some_and(|path| drawn.contains(path));
        if !still_visible {
            if self.hosts.group_query().trim().is_empty() {
                self.focused_group_path = None;
            } else {
                self.focused_group_path = drawn.first().cloned();
                self.group_scroll
                    .scroll_to_item(0, gpui::ScrollStrategy::Top);
            }
        }
    }

    /// Clears `focused_group_path` when host search hides the currently focused group,
    /// preserving `group_scroll` and leaving `None` untouched (R10).
    pub(super) fn prune_hidden_focused_group(&mut self) {
        if let Some(current) = &self.focused_group_path
            && !self.drawn_group_paths().contains(current)
        {
            self.focused_group_path = None;
        }
    }

    /// Clears the independent sidebar group locator without touching host search/filters/sort,
    /// and migrates keyboard focus safely back into the visible group tree (R9, R10).
    pub(super) fn clear_group_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.group_search
            .update(cx, |field, cx| field.set_text(String::new(), cx));
        self.hosts.set_group_query(String::new());
        let drawn = self.drawn_group_paths();
        let target = self
            .focused_group_path
            .as_ref()
            .filter(|path| drawn.contains(path))
            .cloned()
            .or_else(|| match self.hosts.section() {
                HomeSection::Group(path) if drawn.contains(&path) => Some(path),
                _ => drawn.first().cloned(),
            });
        if let Some(path) = target {
            self.focus_group_row(&path, window, cx);
        } else {
            self.focused_group_path = None;
            window.focus(&self.sidebar_place_focus[0].clone());
            cx.notify();
        }
    }

    /// Activates the highlighted (or first) group from the sidebar group locator on Enter (R9).
    pub(super) fn activate_located_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drawn = self.drawn_group_paths();
        let target = self
            .focused_group_path
            .as_ref()
            .filter(|path| drawn.contains(path))
            .cloned()
            .or_else(|| drawn.first().cloned());
        if let Some(path) = target {
            self.show_home_section(HomeSection::Group(path.clone()), cx);
            self.focus_group_row(&path, window, cx);
        }
    }

    /// The sidebar group whose row holds the keys, if one is currently visible.
    pub(super) fn focused_group(&self, window: &Window) -> Option<GroupPath> {
        if !self.group_list_focus.is_focused(window) {
            return None;
        }
        let path = self.focused_group_path.as_ref()?;
        self.drawn_group_paths()
            .contains(path)
            .then(|| path.clone())
    }

    /// The groups the sidebar draws, top to bottom: the rows the keyboard walks.
    pub(super) fn drawn_group_paths(&self) -> Vec<GroupPath> {
        self.sidebar_group_rows()
            .into_iter()
            .map(|row| row.path)
            .collect()
    }

    /// Gives the keys to one sidebar group row and scrolls it into view (R10).
    pub(super) fn focus_group_row(
        &mut self,
        path: &GroupPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focused_group_path = Some(path.clone());
        window.focus(&self.group_list_focus);
        let drawn = self.drawn_group_paths();
        if let Some(idx) = drawn.iter().position(|candidate| candidate == path) {
            self.group_scroll
                .scroll_to_item(idx, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Shift+Tab from the search or the list: the keys go to the sidebar, on the group
    /// shown or else the first one (when groups are drawn), or the active sidebar place.
    pub(super) fn focus_sidebar_groups(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sidebar_keyboard_focus = true;
        let drawn = if self.home_sidebar_folded() {
            Vec::new()
        } else {
            self.drawn_group_paths()
        };
        let target = match self.hosts.section() {
            HomeSection::Group(shown) if drawn.contains(&shown) => Some(shown),
            _ => drawn.first().cloned(),
        };
        if let Some(target) = target {
            self.focus_group_row(&target, window, cx);
            return true;
        }
        if self.home_sidebar_folded() && matches!(self.hosts.section(), HomeSection::Group(_)) {
            window.focus(&self.sidebar_groups_focus.clone());
            cx.notify();
            return true;
        }
        let place_slot = match self.hosts.section() {
            HomeSection::All | HomeSection::Group(_) => 0,
            HomeSection::Favorites => 1,
            HomeSection::Recent => 2,
            HomeSection::Vault => 3,
        };
        window.focus(&self.sidebar_place_focus[place_slot].clone());
        cx.notify();
        true
    }

    /// The keys of the sidebar's places and group rows while one holds the keyboard (ADR-3):
    /// ↑↓ walk All, Favorites, Recent, the vault and the groups; Left/Right collapse and
    /// expand a group branch; F2 renames a group; Delete asks to delete a group; Enter/Space
    /// activates the focused entry; Tab goes to a group's "⋯" and then back to the search,
    /// and Escape to the list.
    pub(super) fn home_group_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        #[derive(Clone, PartialEq, Eq)]
        enum SidebarStop {
            Place(usize, HomeSection),
            Groups,
            Group(GroupPath),
        }

        // The "⋯" of a row is one step on from the row. A key it has no use for goes back
        // to the row and is read there.
        if self.group_more_focus.is_focused(window) {
            let modifiers = event.keystroke.modifiers;
            let bare = modifiers.number_of_modifiers() == 0;
            let back = modifiers.shift && modifiers.number_of_modifiers() == 1;
            match event.keystroke.key.as_str() {
                // The focused button runs when the key comes up.
                "enter" | "space" if bare => return false,
                "tab" if bare => {
                    self.focus_hosts_search(window, cx);
                    return true;
                }
                key => {
                    window.focus(&self.group_list_focus);
                    cx.notify();
                    if (key == "tab" && back) || (key == "escape" && bare) {
                        return true;
                    }
                }
            }
        }
        let group_search_focused = self.group_search.read(cx).focus_handle().is_focused(window);
        if group_search_focused {
            if !self.home_shown() || self.hosts_keys_blocked() {
                return false;
            }
            let modifiers = &event.keystroke.modifiers;
            if modifiers.number_of_modifiers() != 0 {
                return false;
            }
            let key = event.keystroke.key.as_str();
            if matches!(key, "up" | "down") {
                let drawn = self.drawn_group_paths();
                if drawn.is_empty() {
                    return true;
                }
                let current_idx = self
                    .focused_group_path
                    .as_ref()
                    .and_then(|p| drawn.iter().position(|c| c == p));
                let next_idx = match (current_idx, key) {
                    (Some(idx), "down") => (idx + 1).min(drawn.len() - 1),
                    (Some(idx), "up") => idx.saturating_sub(1),
                    (None, "down") => 0,
                    (None, _) => drawn.len() - 1,
                    _ => 0,
                };
                self.sidebar_keyboard_focus = true;
                self.focused_group_path = Some(drawn[next_idx].clone());
                self.group_scroll
                    .scroll_to_item(next_idx, gpui::ScrollStrategy::Center);
                cx.notify();
                return true;
            }
            return false;
        }

        let focused_place = self
            .sidebar_place_focus
            .iter()
            .position(|handle| handle.is_focused(window));
        let groups_btn_focused = self.sidebar_groups_focus.is_focused(window);
        let focused_group = self.focused_group(window);
        let group_list_focused = self.group_list_focus.is_focused(window);
        if focused_place.is_none()
            && !groups_btn_focused
            && focused_group.is_none()
            && group_list_focused
        {
            if !self.home_shown() || self.hosts_keys_blocked() {
                return false;
            }
            let modifiers = &event.keystroke.modifiers;
            if modifiers.number_of_modifiers() != 0 {
                return false;
            }
            let key = event.keystroke.key.as_str();
            let drawn = if self.home_sidebar_folded() {
                Vec::new()
            } else {
                self.drawn_group_paths()
            };
            match key {
                "tab" => {
                    self.focus_hosts_search(window, cx);
                    return true;
                }
                "escape" => {
                    let handle = self.destination_focus(self.workspace.destination()).clone();
                    window.focus(&handle);
                    cx.notify();
                    return true;
                }
                "down" => {
                    self.sidebar_keyboard_focus = true;
                    if let Some(first) = drawn.first().cloned() {
                        self.focus_group_row(&first, window, cx);
                    }
                    return true;
                }
                "up" => {
                    self.sidebar_keyboard_focus = true;
                    if let Some(last) = drawn.last().cloned() {
                        self.focus_group_row(&last, window, cx);
                    } else {
                        window.focus(&self.sidebar_place_focus[3].clone());
                        cx.notify();
                    }
                    return true;
                }
                "enter" | "space" => {
                    if let Some(first) = drawn.first().cloned() {
                        self.focus_group_row(&first, window, cx);
                        self.show_home_section(HomeSection::Group(first), cx);
                        return true;
                    }
                    return false;
                }
                _ => return false,
            }
        }
        let current = match (focused_place, groups_btn_focused, focused_group) {
            (Some(0), _, _) => SidebarStop::Place(0, HomeSection::All),
            (Some(1), _, _) => SidebarStop::Place(1, HomeSection::Favorites),
            (Some(2), _, _) => SidebarStop::Place(2, HomeSection::Recent),
            (Some(3), _, _) => SidebarStop::Place(3, HomeSection::Vault),
            (_, true, _) => SidebarStop::Groups,
            (_, _, Some(path)) => SidebarStop::Group(path),
            _ => return false,
        };
        if !self.home_shown() || self.hosts_keys_blocked() {
            return false;
        }
        let modifiers = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key == "tab" && modifiers.number_of_modifiers() == 0 {
            if let SidebarStop::Group(path) = &current {
                self.sidebar_keyboard_focus = true;
                self.focus_group_row(path, window, cx);
                window.focus(&self.group_more_focus);
            } else {
                self.focus_hosts_search(window, cx);
            }
            return true;
        }
        if modifiers.number_of_modifiers() != 0 {
            return false;
        }

        let mut stops = vec![
            SidebarStop::Place(0, HomeSection::All),
            SidebarStop::Place(1, HomeSection::Favorites),
            SidebarStop::Place(2, HomeSection::Recent),
            SidebarStop::Place(3, HomeSection::Vault),
        ];
        if self.home_sidebar_folded() {
            stops.push(SidebarStop::Groups);
        } else {
            for path in &self.drawn_group_paths() {
                stops.push(SidebarStop::Group(path.clone()));
            }
        }

        match (&current, key) {
            (SidebarStop::Group(path), "f2") => {
                self.open_group_dialog(GroupAction::Rename(path.clone()), window, cx);
                true
            }
            (SidebarStop::Group(path), "delete" | "backspace") => {
                self.open_group_dialog(GroupAction::Delete(path.clone()), window, cx);
                true
            }
            (SidebarStop::Group(path), "left") => {
                let all_paths = crate::app::hosts::drawn_paths(&self.book, &self.groups);
                let has_children = all_paths
                    .iter()
                    .any(|candidate| candidate.parent().as_ref() == Some(path));
                if has_children && self.hosts.is_expanded(path) {
                    self.hosts.set_expanded(path, false);
                    cx.notify();
                } else if let Some(parent) = path.parent() {
                    self.focus_group_row(&parent, window, cx);
                }
                true
            }
            (SidebarStop::Group(path), "right") => {
                let all_paths = crate::app::hosts::drawn_paths(&self.book, &self.groups);
                let has_children = all_paths
                    .iter()
                    .any(|candidate| candidate.parent().as_ref() == Some(path));
                if has_children && !self.hosts.is_expanded(path) {
                    self.hosts.set_expanded(path, true);
                    cx.notify();
                }
                true
            }
            (SidebarStop::Group(path), "enter" | "space") => {
                self.show_home_section(HomeSection::Group(path.clone()), cx);
                true
            }
            (SidebarStop::Place(_, section), "enter" | "space") => {
                self.show_home_section(section.clone(), cx);
                true
            }
            (SidebarStop::Groups, "enter" | "space") => {
                self.set_workbench_left_mode(
                    crate::app::workbench::WorkbenchLeftMode::Expanded,
                    cx,
                );
                let drawn = self.drawn_group_paths();
                if let Some(first) = drawn.first().cloned() {
                    self.focus_group_row(&first, window, cx);
                } else {
                    window.focus(&self.sidebar_place_focus[0].clone());
                    cx.notify();
                }
                true
            }
            (_, "up" | "down") => {
                self.sidebar_keyboard_focus = true;
                if let Some(here) = stops.iter().position(|stop| *stop == current) {
                    let next = if key == "up" {
                        here.saturating_sub(1)
                    } else {
                        (here + 1).min(stops.len() - 1)
                    };
                    match &stops[next] {
                        SidebarStop::Place(slot, _) => {
                            window.focus(&self.sidebar_place_focus[*slot].clone());
                            cx.notify();
                        }
                        SidebarStop::Groups => {
                            window.focus(&self.sidebar_groups_focus.clone());
                            cx.notify();
                        }
                        SidebarStop::Group(path) => {
                            self.focus_group_row(path, window, cx);
                        }
                    }
                }
                true
            }
            (_, "escape") => {
                let handle = self.destination_focus(self.workspace.destination()).clone();
                window.focus(&handle);
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// The right side of the page: its title, the search, what the page has to say, and the
    /// list.
    fn home_main(&self, list: &HostList, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let ux = copy::ux();
        let short = self.viewport_height < metrics.scale(SHORT_HEIGHT);

        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .when(!short, |body| body.min_h_0())
            .gap(metrics.space(spacing::SNUG))
            .px(self.page_margin())
            // The list goes on to the foot of the window, and each line ends with a gap.
            .pt(metrics.roomy(spacing::SNUG, spacing::BASE))
            .children(
                self.local_error
                    .as_ref()
                    .map(|reason| self.notice_line(reason.clone(), Tone::Danger)),
            );
        // While the host or connection dialog is open, its own refusals are shown inside it.
        if let Some(message) = self.hosts.message().filter(|message| {
            !(message.failed() && (self.host_fields.is_some() || self.protocol_fields.is_some()))
        }) {
            // A calm card with the tone on its edge rather than a block flooded with it
            // (ADR-2, ADR-9).
            let tone = if message.failed() {
                Tone::Danger
            } else {
                Tone::Positive
            };
            body = body.child(
                components::callout_frame(tone, "hosts.message", metrics)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(message.text().to_owned())),
                    )
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .id("hosts.message.dismiss")
                            .debug_selector(|| "hosts.message.dismiss".to_owned())
                            .size(metrics.hit_target())
                            .tooltip(components::tooltip(copy::ux().banner_dismiss))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.hosts.clear_message();
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(problem) = &self.group_problem {
            body = body.child(
                components::callout_frame(Tone::Danger, "hosts.group.problem", metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(problem.clone())),
                ),
            );
        }
        // A file that could not be read holds saving back; the list says so and
        // offers to read it again (R7).
        if let Some(banner) = self.data_guard_banner("hosts.guard", cx) {
            body = body.child(banner);
        }
        // A list narrowed or ordered by the filter menu says so, and offers one press to
        // drop it: a filter that hides hosts without naming itself is how a list looks
        // empty for no reason (R4, R11).
        let status = self.hosts.filter().status();
        let protocol = self.hosts.filter().protocol();
        let active_tag = self.hosts.filter().tag().map(str::to_owned);
        let sort_applies = self.hosts.section() != HomeSection::Recent;
        let sort = self.hosts.sort();
        let sort_active = sort_applies && sort != HostSort::Saved;
        let filtered = self.host_filters_active();
        if status != HostStatusFilter::Any
            || protocol != HostProtocolFilter::All
            || active_tag.is_some()
            || sort_active
        {
            let mut chips = div()
                .flex()
                .flex_none()
                .items_center()
                .flex_wrap()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "hosts.filters".to_owned());
            if protocol != HostProtocolFilter::All {
                chips = chips.child(
                    components::chip(format!("{} ×", protocol.label(ux)), Tone::Accent, metrics)
                        .id("hosts.filter.protocol")
                        .debug_selector(|| "hosts.filter.protocol".to_owned())
                        .cursor_pointer()
                        .tooltip(components::tooltip(HostProtocolFilter::All.label(ux)))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.hosts.set_protocol_filter(HostProtocolFilter::All);
                            this.reset_host_results();
                            this.focus_hosts_search(window, cx);
                        })),
                );
            }
            if status != HostStatusFilter::Any {
                chips = chips.child(
                    components::chip(format!("{} ×", status.label(ux)), Tone::Accent, metrics)
                        .id("hosts.filter.status")
                        .debug_selector(|| "hosts.filter.status".to_owned())
                        .cursor_pointer()
                        .tooltip(components::tooltip(HostStatusFilter::Any.label(ux)))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.hosts.set_status_filter(HostStatusFilter::Any);
                            this.reset_host_results();
                            this.focus_hosts_search(window, cx);
                        })),
                );
            }
            if let Some(tag) = active_tag {
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                chips = chips.child(
                    components::chip(
                        format!("{}: #{tag} ×", ops.host_filter_tag_prefix),
                        Tone::Accent,
                        metrics,
                    )
                    .id("hosts.filter.tag")
                    .debug_selector(|| "hosts.filter.tag".to_owned())
                    .cursor_pointer()
                    .tooltip(components::tooltip(ops.host_filter_all_tags))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.hosts.set_tag_filter(None);
                        this.reset_host_results();
                        this.focus_hosts_search(window, cx);
                    })),
                );
            }
            if sort_active {
                chips = chips.child(
                    components::chip(
                        format!("{} · {} ×", ux.home_sort_label, sort.label(ux)),
                        Tone::Neutral,
                        metrics,
                    )
                    .id("hosts.filter.sort")
                    .debug_selector(|| "hosts.filter.sort".to_owned())
                    .cursor_pointer()
                    .tooltip(components::tooltip(HostSort::Saved.label(ux)))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.hosts.set_sort(HostSort::Saved);
                        this.reset_host_results();
                        this.focus_hosts_search(window, cx);
                    })),
                );
            }
            body =
                body.child(chips.when(filtered, |chips| {
                    chips.child(
                        components::compact_button(ux.hosts_filter_clear, Variant::Ghost, metrics)
                            .id("hosts.filter.clear")
                            .debug_selector(|| "hosts.filter.clear".to_owned())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_host_narrowing(window, cx)
                            })),
                    )
                }));
        }
        if !self.hosts.selected().is_empty() {
            body = body.child(self.hosts_selection_strip(list, cx));
        }
        body = body.child(self.hosts_body(list, cx));

        let column = components::centered_page_column(self.home_content_max_width(), metrics)
            .flex_1()
            .when(!short, |column| column.min_h_0())
            .child(self.home_head(list, cx))
            .child(self.home_search_row(window, cx))
            .child(body);

        div()
            .id("home.scroll")
            .track_scroll(&self.home_scroll)
            .debug_selector(|| "home".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            // A short window scrolls the head and the list as one column, so the list keeps
            // the height it needs instead of being squeezed under the search.
            .when(short, |column| {
                column.min_h_0().overflow_y_scroll().overflow_x_hidden()
            })
            .when(!short, |column| column.min_h_0().overflow_hidden())
            .child(column)
    }

    fn home_welcome_shown(&self) -> bool {
        self.book.hosts().is_empty()
            && self.book.connections().is_empty()
            && self.hosts.section() == HomeSection::All
            && !self.host_filters_active()
    }

    /// The title of the page, the number of hosts a search or a filter found, and the two
    /// commands of the page: its "⋯" menu and the one primary action, a new host (R4, R7).
    fn home_head(&self, list: &HostList, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let count = self.host_filters_active().then(|| {
            components::page_count(
                format!("{} / {}", list.matched_len(), list.total()),
                metrics,
            )
            .into_any_element()
        });
        let more_open = self.home_menu == Some(HomeMenu::More);
        let more_anchor = self.home_more_anchor.clone();
        let more = div()
            .relative()
            .flex_none()
            .child(
                components::toggle_icon_button(Icon::More, more_open, metrics)
                    .id("hosts.more")
                    .debug_selector(|| "hosts.more".to_owned())
                    .when(!more_open, |button| {
                        button.tooltip(components::tooltip(ux.home_card_more))
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_home_menu(HomeMenu::More, cx);
                    })),
            )
            .child(
                gpui::canvas(
                    move |bounds, _window, _cx| more_anchor.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        let new_tip = format!(
            "{} ({})",
            strings.primary_hosts,
            self.secondary_key_label("n")
        );
        let new_host = components::icon_label_button(
            Icon::Plus,
            strings.primary_hosts,
            // The page's own answer is the solid button while it has one: the welcome's, or
            // "connect now" for a typed address.
            if self.home_welcome_shown() || self.home_direct_target().is_some() {
                Variant::Ghost
            } else {
                Variant::Primary
            },
            metrics,
        )
        .h(metrics.control_height())
        .id("hosts.new")
        .debug_selector(|| "hosts.new".to_owned())
        .tooltip(components::tooltip(SharedString::from(new_tip)))
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.home_menu = None;
            this.open_create_host(cx);
        }));
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(more)
            .child(new_host);
        components::page_header(
            self.home_title(),
            count,
            Some(actions.into_any_element()),
            metrics,
        )
        .px(self.page_margin())
    }

    /// The one search over the list, with the filter behind its icon.
    fn home_search_row(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let has_records = !self.book.hosts().is_empty() || !self.book.connections().is_empty();
        let focused = self.hosts_search.read(cx).focus_handle().is_focused(window);
        let search = div()
            .flex_1()
            .min_w(metrics.scale(SEARCH_MIN_WIDTH))
            .debug_selector(|| "hosts.search".to_owned())
            .child(components::search_field(
                self.hosts_search.clone().into_any_element(),
                None,
                None,
                if focused {
                    ControlState::Focused
                } else {
                    ControlState::Resting
                },
                metrics,
            ));

        let narrowing = self.hosts.filter().status() != HostStatusFilter::Any
            || self.hosts.filter().protocol() != HostProtocolFilter::All
            || self.hosts.filter().tag().is_some()
            || (self.hosts.section() != HomeSection::Recent
                && self.hosts.sort() != HostSort::Saved);
        let filter_open = self.home_menu == Some(HomeMenu::Filter);
        let filter_anchor = self.home_filter_anchor.clone();
        let filter = div()
            .relative()
            .flex_none()
            .child(
                components::toggle_icon_button(Icon::Filter, narrowing || filter_open, metrics)
                    .id("hosts.filter")
                    .track_focus(&self.home_filter_focus)
                    .focus(|style| {
                        style
                            .border_1()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .on_key_down(cx.listener(Self::home_filter_key))
                    .debug_selector(|| "hosts.filter".to_owned())
                    .when(!filter_open, |button| {
                        button.tooltip(components::tooltip(ux.home_filter))
                    })
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.home_filter_row = FilterRow::Protocol;
                        window.focus(&this.home_filter_focus);
                        this.toggle_home_menu(HomeMenu::Filter, cx);
                    })),
            )
            .child(
                gpui::canvas(
                    move |bounds, _window, _cx| filter_anchor.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        div()
            .debug_selector(|| "hosts.toolbar".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .px(self.page_margin())
            .child(search)
            .when(has_records || narrowing, |row| row.child(filter))
    }

    /// The menu open over the home page, if one is: the filter, the "⋯" or a group's.
    pub(super) fn home_menu_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(choice) = &self.hosts.session_choice {
            if self.home_page_shown()
                && self.split_picker_focus.is_focused(window)
                && self.tab_list.is_none()
            {
                return Some(self.host_session_picker(choice, window, cx));
            }
            // A global shortcut can move focus without pressing the backdrop.
            // Never reopen an old host's choices when the tab list gets focus.
            self.hosts.session_choice = None;
        }
        let menu = self.home_menu.clone()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let viewport = window.viewport_size();
        let below = |anchor: gpui::Bounds<Pixels>| {
            gpui::point(
                anchor.left(),
                anchor.bottom() + metrics.space(spacing::HAIRLINE),
            )
        };
        let (card, position) = match menu {
            HomeMenu::Filter => {
                // Three questions, one line each: which protocol, which state, which
                // order. A segmented row answers each with every choice in view, so
                // the panel is four lines high instead of a column of thirteen that
                // covered the list, and it stays open while the answers are combined -
                // the list behind it narrows with every press.
                let ringed =
                    |row| self.home_filter_focus.is_focused(window) && self.home_filter_row == row;
                let row = |label: &'static str, control: Div| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(metrics.space(spacing::HALF))
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .font_weight(metrics.medium_weight())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(label),
                        )
                        .child(control)
                };
                let mut protocols = components::segmented_lines(metrics);
                for protocol in HostProtocolFilter::ALL {
                    let chosen = self.hosts.filter().protocol() == protocol;
                    protocols = protocols.child(
                        components::segment(protocol.label(ux), chosen, metrics)
                            .id(protocol.debug_selector())
                            .when(chosen && ringed(FilterRow::Protocol), |button| {
                                button.border_color(theme::swatch(palette::FOCUS_RING))
                            })
                            .debug_selector(move || protocol.debug_selector().to_owned())
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.home_filter_row = FilterRow::Protocol;
                                window.focus(&this.home_filter_focus);
                                this.hosts.set_protocol_filter(protocol);
                                this.reset_host_results();
                                cx.notify();
                            })),
                    );
                }
                let mut statuses = components::segmented_lines(metrics);
                for status in HostStatusFilter::ALL {
                    let chosen = self.hosts.filter().status() == status;
                    statuses = statuses.child(
                        components::segment(status.label(ux), chosen, metrics)
                            .id(status.debug_selector())
                            .when(chosen && ringed(FilterRow::Status), |button| {
                                button.border_color(theme::swatch(palette::FOCUS_RING))
                            })
                            .debug_selector(move || status.debug_selector().to_owned())
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.home_filter_row = FilterRow::Status;
                                window.focus(&this.home_filter_focus);
                                this.hosts.set_status_filter(status);
                                this.reset_host_results();
                                cx.notify();
                            })),
                    );
                }
                let mut card = components::menu_card("hosts.filter.menu", metrics)
                    .w(metrics.scale(FILTER_PANEL_WIDTH))
                    .max_w(viewport.width - metrics.space(spacing::BASE * 2.0))
                    .gap(metrics.space(spacing::SNUG))
                    .p(metrics.space(spacing::SNUG))
                    .child(row(ux.hosts_protocol_label, protocols))
                    .child(row(ux.hosts_status_label, statuses));
                let saved_tags = all_host_tags(&self.book);
                if !saved_tags.is_empty() {
                    let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                    let active_tag = self.hosts.filter().tag().map(str::to_lowercase);
                    let mut tags_row = components::segmented_lines(metrics)
                        .debug_selector(|| "hosts.filter.tags".to_owned());
                    tags_row = tags_row.child(
                        components::segment(
                            ops.host_filter_all_tags,
                            active_tag.is_none(),
                            metrics,
                        )
                        .id("hosts.filter.tag.all")
                        .debug_selector(|| "hosts.filter.tag.all".to_owned())
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                window.focus(&this.home_filter_focus);
                                this.hosts.set_tag_filter(None);
                                this.reset_host_results();
                                cx.notify();
                            },
                        )),
                    );
                    for (t_idx, tag) in saved_tags.into_iter().enumerate() {
                        let chosen = active_tag.as_deref() == Some(tag.to_lowercase().as_str());
                        let tag_value = tag.clone();
                        tags_row = tags_row.child(
                            components::segment(format!("#{tag}"), chosen, metrics)
                                .id(SharedString::from(format!("hosts.filter.tag.{t_idx}")))
                                .debug_selector(move || format!("hosts.filter.tag.{t_idx}"))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    window.focus(&this.home_filter_focus);
                                    this.hosts.set_tag_filter(Some(tag_value.clone()));
                                    this.reset_host_results();
                                    cx.notify();
                                })),
                        );
                    }
                    card = card.child(row(ops.host_tags_label, tags_row));
                }
                // The recent view is ordered by when, so it offers no other order.
                if self.hosts.section() != HomeSection::Recent {
                    let mut sorts = components::segmented_lines(metrics);
                    for sort in HostSort::ALL {
                        let chosen = self.hosts.sort() == sort;
                        sorts = sorts.child(
                            components::segment(sort.label(ux), chosen, metrics)
                                .id(sort.debug_selector())
                                .when(chosen && ringed(FilterRow::Sort), |button| {
                                    button.border_color(theme::swatch(palette::FOCUS_RING))
                                })
                                .debug_selector(move || sort.debug_selector().to_owned())
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.home_filter_row = FilterRow::Sort;
                                    window.focus(&this.home_filter_focus);
                                    this.hosts.set_sort(sort);
                                    this.reset_host_results();
                                    cx.notify();
                                })),
                        );
                    }
                    card = card.child(row(ux.home_sort_label, sorts));
                }
                if self.host_filters_active() {
                    card = card.child(
                        components::compact_button(ux.hosts_filter_clear, Variant::Ghost, metrics)
                            .id("hosts.filter.menu.clear")
                            .debug_selector(|| "hosts.filter.menu.clear".to_owned())
                            .when(ringed(FilterRow::Clear), |button| {
                                button
                                    .border_1()
                                    .border_color(theme::swatch(palette::FOCUS_RING))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_host_narrowing(window, cx)
                            })),
                    );
                }
                // Hung from the button's right edge, so a toolbar on the window's right
                // keeps the panel inside the window.
                let anchor = self.home_filter_anchor.get();
                let width = metrics
                    .scale(FILTER_PANEL_WIDTH)
                    .min(viewport.width - metrics.space(spacing::BASE * 2.0));
                let position = gpui::point(
                    (anchor.right() - width).max(metrics.space(spacing::BASE)),
                    anchor.bottom() + metrics.space(spacing::HAIRLINE),
                );
                (card, position)
            }
            HomeMenu::More => {
                let words = copy::import_for(self.workspace.locale());
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                let grid_mode = self.hosts_grid_mode();
                let mut card = components::menu_card("hosts.more.menu", metrics)
                    .w(metrics.scale(MENU_WIDTH))
                    .child(
                        components::menu_entry_selected(
                            minimal.hosts_view_list,
                            "hosts.more.view.list",
                            Some(Icon::TabList),
                            true,
                            false,
                            !grid_mode,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.set_hosts_view_mode(false, cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry_selected(
                            minimal.hosts_view_grid,
                            "hosts.more.view.grid",
                            Some(Icon::Grid),
                            true,
                            false,
                            grid_mode,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.set_hosts_view_mode(true, cx);
                            },
                        )),
                    )
                    .child(components::menu_divider(metrics))
                    .child(
                        components::menu_entry(
                            strings.new_window,
                            "hosts.more.new_window",
                            Some(Icon::Maximize),
                            true,
                            false,
                            metrics,
                        )
                        .children(
                            self.keymap
                                .label("window.new")
                                .map(|shortcut| components::menu_shortcut(shortcut, metrics)),
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_new_window(cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            self.templates_title(),
                            "hosts.more.templates",
                            Some(Icon::Grid),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_home_menu(cx);
                            this.open_templates(cx);
                        })),
                    )
                    .child(components::menu_divider(metrics))
                    .child(
                        components::menu_entry(
                            ux.home_more_quick,
                            "hosts.more.quick",
                            Some(Icon::ArrowRight),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.open_quick_connect(window, cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            strings.import_open,
                            "hosts.import",
                            Some(Icon::Import),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_import(cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            words.home_clients,
                            "hosts.more.clients",
                            Some(Icon::Import),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_client_import(cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            words.home_pull,
                            "hosts.more.pull",
                            Some(Icon::Download),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.pull_from_home(window, cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            copy::backup_for(self.workspace.locale()).home_restore,
                            "hosts.more.restore",
                            Some(Icon::FolderOpen),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.choose_backup_import(cx);
                            },
                        )),
                    )
                    .child(components::menu_divider(metrics))
                    .child(
                        components::menu_entry(
                            ux.hosts_batch_open,
                            "hosts.batch.open.list",
                            Some(Icon::Layers),
                            true,
                            false,
                            metrics,
                        )
                        .tooltip(components::tooltip(ux.hosts_batch_open_hint))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                if !this.batch.view().is_open() {
                                    this.remember_tool_focus_pending = true;
                                }
                                this.open_batch_preview(cx);
                            },
                        )),
                    )
                    .child(components::menu_divider(metrics))
                    .child(
                        components::menu_entry(
                            ux.terminal_snippets_menu,
                            "hosts.more.snippets",
                            Some(Icon::Terminal),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_snippets(false, cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            strings.nav_transfers,
                            "hosts.more.transfers",
                            Some(Icon::Transfer),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_tool(super::shell::Tool::Transfers, cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            strings.nav_forwards,
                            "hosts.more.forwards",
                            Some(Icon::Forward),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.open_global_forwards(window, cx);
                            },
                        )),
                    )
                    .when(self.notes_enabled, |card| {
                        card.child(
                            components::menu_entry(
                                copy::notes_for(self.workspace.locale()).title,
                                "hosts.more.notes",
                                Some(Icon::File),
                                true,
                                false,
                                metrics,
                            )
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_notes_tool(cx);
                                },
                            )),
                        )
                    })
                    .when(self.ai_enabled, |card| {
                        card.child(
                            components::menu_entry(
                                copy::ai_for(self.workspace.locale()).panel_title,
                                "hosts.more.ai",
                                Some(Icon::Sparkle),
                                true,
                                false,
                                metrics,
                            )
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_ai_panel(cx);
                                },
                            )),
                        )
                    });
                // While a group is the place on screen, the same rename and delete the
                // group's right-click menu offers are here too, so they have a visible
                // button and not only a right press.
                if let HomeSection::Group(path) = self.hosts.section() {
                    let new_host_group = path.clone();
                    let new_sub = path.clone();
                    let defaults_group = path.clone();
                    let rename = path.clone();
                    let delete = path;
                    card = card
                        .child(components::menu_divider(metrics))
                        .child(
                            components::menu_entry(
                                minimal.group_defaults_action,
                                "hosts.more.group.defaults",
                                Some(Icon::Settings),
                                true,
                                false,
                                metrics,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_group_defaults_dialog(
                                        defaults_group.clone(),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            components::menu_entry(
                                ux.hosts_group_new_host_here,
                                "hosts.more.group.new_host",
                                Some(Icon::Plus),
                                true,
                                false,
                                metrics,
                            )
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_create_host_in_group(
                                        Some(new_host_group.clone()),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            components::menu_entry(
                                ux.hosts_group_new_subgroup,
                                "hosts.more.group.create_sub",
                                Some(Icon::Folder),
                                true,
                                false,
                                metrics,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_group_dialog(
                                        GroupAction::CreateUnder(new_sub.clone()),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            components::menu_entry(
                                ux.hosts_group_rename,
                                "hosts.more.group.rename",
                                Some(Icon::Pencil),
                                true,
                                false,
                                metrics,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_group_dialog(
                                        GroupAction::Rename(rename.clone()),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            components::menu_entry(
                                ux.hosts_group_delete,
                                "hosts.more.group.delete",
                                Some(Icon::Trash),
                                true,
                                true,
                                metrics,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.close_home_menu(cx);
                                    this.open_group_dialog(
                                        GroupAction::Delete(delete.clone()),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        );
                }
                (card, below(self.home_more_anchor.get()))
            }
            HomeMenu::Group(path, position) => {
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                let new_host_group = path.clone();
                let new_sub = path.clone();
                let defaults_group = path.clone();
                let rename = path.clone();
                let delete = path;
                let card = components::menu_card("hosts.group.menu", metrics)
                    .child(
                        components::menu_entry(
                            minimal.group_defaults_action,
                            "hosts.group.defaults.open",
                            Some(Icon::Settings),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.open_group_defaults_dialog(defaults_group.clone(), window, cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            ux.hosts_group_new_host_here,
                            "hosts.group.new_host.open",
                            Some(Icon::Plus),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_create_host_in_group(Some(new_host_group.clone()), cx);
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            ux.hosts_group_new_subgroup,
                            "hosts.group.create_sub.open",
                            Some(Icon::Folder),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.open_group_dialog(
                                    GroupAction::CreateUnder(new_sub.clone()),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(components::menu_divider(metrics))
                    .child({
                        let open_all_path = delete.clone();
                        components::menu_entry(
                            ux.hosts_group_open_all,
                            "hosts.group.open_all.open",
                            Some(Icon::ArrowRight),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.open_group_hosts(&open_all_path, cx);
                            },
                        ))
                    })
                    .child({
                        let expand_path = delete.clone();
                        components::menu_entry(
                            ux.hosts_group_expand_branch,
                            "hosts.group.expand.open",
                            Some(Icon::ChevronDown),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.set_group_branch_expanded(&expand_path, true, cx);
                            },
                        ))
                    })
                    .child({
                        let collapse_path = delete.clone();
                        components::menu_entry(
                            ux.hosts_group_collapse_branch,
                            "hosts.group.collapse.open",
                            Some(Icon::ChevronRight),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.close_home_menu(cx);
                                this.set_group_branch_expanded(&collapse_path, false, cx);
                            },
                        ))
                    })
                    .child(components::menu_divider(metrics))
                    .child(
                        components::menu_entry(
                            ux.hosts_group_rename,
                            "hosts.group.rename.open",
                            Some(Icon::Pencil),
                            true,
                            false,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.open_group_dialog(
                                    GroupAction::Rename(rename.clone()),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        components::menu_entry(
                            ux.hosts_group_delete,
                            "hosts.group.delete.open",
                            Some(Icon::Trash),
                            true,
                            true,
                            metrics,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.close_home_menu(cx);
                                this.open_group_dialog(
                                    GroupAction::Delete(delete.clone()),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
                (card, position)
            }
        };
        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("home.menu.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                                this.dismiss_home_menu(window, cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(position)
                            .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                            .child(
                                div().occlude().child(components::menu_enter(
                                    card.id("home.menu.scroll")
                                        .max_h(
                                            (viewport.height - metrics.space(spacing::LOOSE))
                                                .max(metrics.scale(MENU_MIN_HEIGHT)),
                                        )
                                        .overflow_y_scroll(),
                                    "home.menu.enter",
                                )),
                            ),
                    ),
            ),
        )
    }

    /// What the selection holds, what it covers, and what can be done with it.
    fn hosts_selection_strip(&self, list: &HostList, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let count = copy::fill(
            ux.hosts_selection_count,
            &[("count", &self.hosts.selected_count().to_string())],
        );
        // "Select all" takes what the list shows now - the search and the filters
        // decide that - which is what a person who pressed it was looking at. The scope
        // switch and its two captions that used to sit here asked a question nobody had.
        let in_scope = list.ids_in_scope(self.hosts.scope()).to_vec();
        let has_ssh_selected = self
            .hosts
            .selected()
            .ids()
            .iter()
            .any(|id| self.book.host(*id).is_some());

        div()
            .flex()
            .flex_none()
            .items_center()
            .flex_wrap()
            .gap(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HALF))
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(palette::ACCENT_TINT))
            .debug_selector(|| "hosts.selection".to_owned())
            .child(
                div()
                    .flex_none()
                    .px(metrics.space(spacing::HALF))
                    .text_size(metrics.label_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    .debug_selector(|| "hosts.selection.count".to_owned())
                    .child(SharedString::from(count)),
            )
            .child(
                components::compact_button(ux.hosts_select_scope, Variant::Ghost, metrics)
                    .id("hosts.select.scope")
                    .debug_selector(|| "hosts.select.scope".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.select_hosts_in_scope(in_scope.clone(), cx);
                    })),
            )
            .child(
                components::compact_button(ux.hosts_select_none, Variant::Ghost, metrics)
                    .id("hosts.select.none")
                    .debug_selector(|| "hosts.select.none".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.hosts.clear_selection();
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child({
                let btn = components::compact_button(ux.hosts_bulk_edit, Variant::Ghost, metrics)
                    .id("hosts.select.bulk")
                    .debug_selector(|| "hosts.select.bulk".to_owned())
                    .tooltip(components::tooltip(ux.hosts_selection_ssh_only));
                if has_ssh_selected {
                    btn.on_click(cx.listener(|this, _event, window, cx| {
                        this.open_host_bulk_edit(window, cx);
                    }))
                } else {
                    btn.opacity(0.45).cursor_default()
                }
            })
            .child({
                let btn =
                    components::compact_button(ux.hosts_connect_selected, Variant::Ghost, metrics)
                        .id("hosts.select.connect")
                        .debug_selector(|| "hosts.select.connect".to_owned())
                        .tooltip(components::tooltip(ux.hosts_connect_selected_hint));
                if has_ssh_selected {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.connect_selected_hosts(cx);
                    }))
                } else {
                    btn.opacity(0.45).cursor_default()
                }
            })
            .child(
                components::compact_button(ux.hosts_group_move, Variant::Ghost, metrics)
                    .id("hosts.select.move")
                    .debug_selector(|| "hosts.select.move".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_group_dialog(GroupAction::Move, window, cx);
                    })),
            )
            .child({
                let btn = components::compact_button(ux.hosts_batch_open, Variant::Ghost, metrics)
                    .id("hosts.batch.open")
                    .debug_selector(|| "hosts.batch.open".to_owned())
                    // A batch runs commands over SSH; enabled only when the selection includes SSH hosts (R11).
                    .tooltip(components::tooltip(ux.hosts_selection_ssh_only));
                if has_ssh_selected {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        if !this.batch.view().is_open() {
                            this.remember_tool_focus_pending = true;
                        }
                        this.open_batch_preview(cx);
                    }))
                } else {
                    btn.opacity(0.45).cursor_default()
                }
            })
            .child(
                components::compact_button(ux.hosts_delete_selected, Variant::Danger, metrics)
                    .id("hosts.select.delete")
                    .debug_selector(|| "hosts.select.delete".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ask_batch_delete_hosts(cx);
                    })),
            )
    }

    /// Keep the full parsed address visible without requiring hover or moving
    /// focus out of the search. A long name wraps without widening the action.
    fn direct_preview(
        &self,
        target: QuickTarget,
        empty: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let ux = copy::ux();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let enter = self.active_hosts_cursor().is_none();
        let action = if empty {
            "hosts.nomatch.connect"
        } else {
            "hosts.direct.connect"
        };
        let edit_target = target.clone();
        let label = QuickTarget {
            port: Some(target.port.unwrap_or(shellune_core::DEFAULT_SSH_PORT)),
            ..target.clone()
        }
        .label();
        components::spacious_grid_tile(
            if enter {
                ControlState::Selected
            } else {
                ControlState::Resting
            },
            metrics,
        )
        .w_full()
        .mb(metrics.space(spacing::SNUG))
        .id("hosts.direct")
        .debug_selector(|| "hosts.direct".to_owned())
        .gap(metrics.space(spacing::TIGHT))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.body_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "hosts.direct.target".to_owned())
                        .font_weight(metrics.medium_weight())
                        .child(components::line_text(label)),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "hosts.direct.parsed".to_owned())
                        .child(ops.quick_ssh_preview_hint),
                ),
        )
        .child(
            components::compact_button(ops.quick_ssh_options, Variant::Ghost, metrics)
                .id("hosts.direct.edit")
                .debug_selector(|| "hosts.direct.edit".to_owned())
                .tooltip(components::tooltip(ops.quick_ssh_options_hint))
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        if event.click_count() == 1
                            && this.home_direct_target().as_ref() == Some(&edit_target)
                        {
                            this.edit_quick_target(&edit_target, window, cx);
                        }
                    }),
                ),
        )
        .child(
            components::compact_button(ops.quick_ssh_confirm, Variant::Primary, metrics)
                .id(action)
                .debug_selector(move || action.to_owned())
                .when(enter, |button| {
                    button.child(components::kbd_on_primary(ux.home_quick_enter, metrics))
                })
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        // A stale click must never start a different connection.
                        if event.click_count() == 1
                            && !this.hosts_keys_blocked()
                            && this.home_direct_target().as_ref() == Some(&target)
                        {
                            this.connect_quick_target(&target, window, cx);
                        }
                    }),
                ),
        )
    }

    /// Warning banner shown when an explicit `ssh` / `ssh://` direct string is rejected for safety (R6).
    fn direct_rejected(&self, reason: &QuickTargetRejectReason) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        components::banner(Tone::Warning, metrics)
            .debug_selector(|| "hosts.direct.rejected".to_owned())
            .flex_col()
            .items_start()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(ops.quick_ssh_rejected_title),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(reason.message(locale))),
            )
    }

    /// The list, or what an empty one says.
    fn hosts_body(&self, list: &HostList, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let rows = self.host_rows_snapshot(list);
        let short = self.viewport_height < metrics.scale(SHORT_HEIGHT);
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .when(!short, |body| body.min_h_0())
            // The number of records listed is part of the selector, so a test can tell
            // "the search narrowed the list" from "the list did not change" without
            // reading text, and a person reading the manifest sees the same count.
            .debug_selector({
                let shown = list.matched_len();
                move || format!("hosts.list.{shown}")
            });
        let body = match parse_quick_target_detailed(self.hosts.search()) {
            QuickTargetParse::Valid(target) => {
                body.child(self.direct_preview(target, rows.is_empty(), cx))
            }
            QuickTargetParse::Rejected(reason) => body.child(self.direct_rejected(&reason)),
            QuickTargetParse::NotQuickTarget => body,
        };
        if rows.is_empty() {
            return body.child(self.hosts_empty_list(cx));
        }
        // Every record is a borderless list row or spacious grid tile.
        let columns = self.hosts_columns();
        #[allow(clippy::cast_precision_loss)]
        let content = entry_line_height_for(self.host_row_height(), columns, metrics)
            * rows.len().div_ceil(columns) as f32;
        let panel = entry_list_frame(metrics)
            .flex_shrink()
            .when(!short, |panel| panel.min_h_0())
            .h(content)
            .debug_selector(|| "hosts.panel".to_owned())
            .child(self.hosts_virtual_list(rows, cx))
            // The bar comes after the list, so it reads the offsets the list wrote
            // this frame; it draws in the margin beside the cards and takes no room.
            .child(crate::app::scrollbar::for_list(
                "hosts.rows.scrollbar",
                &self.hosts_scroll,
            ));
        body.child(panel)
    }

    /// What a list with no row says: the reason, and what would change it (R1, R3).
    ///
    /// A book with no record at all is the welcome: a new host, an import, the local
    /// terminal or a backup. A search that finds nothing offers to connect to what was
    /// typed when it reads as an address, and to clear the search otherwise. An empty
    /// place says how something gets there. None is a sentence with no next step.
    fn hosts_empty_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let note = |selector: &'static str,
                    icon: Icon,
                    title: SharedString,
                    hint: Option<SharedString>,
                    action: AnyElement| {
            div()
                .w_full()
                .debug_selector(move || selector.to_owned())
                .child(components::empty_state(
                    icon,
                    title,
                    hint,
                    Some(action),
                    metrics,
                ))
                .into_any_element()
        };
        if self.home_welcome_shown() {
            return self.home_welcome(cx);
        }
        if self.host_filters_active() {
            let clear = components::button_sized(
                ux.hosts_filter_clear,
                Variant::Secondary,
                components::ButtonSize::Compact,
                metrics,
            )
            .id("hosts.nomatch.clear")
            .debug_selector(|| "hosts.nomatch.clear".to_owned())
            .on_click(cx.listener(|this, _event, window, cx| {
                this.clear_host_narrowing(window, cx);
            }));
            if self.home_direct_target().is_some() {
                return div()
                    .debug_selector(|| "hosts.nomatch".to_owned())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::SNUG))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(strings.hosts_no_match)
                    .child(clear)
                    .into_any_element();
            }
            return note(
                "hosts.nomatch",
                Icon::Search,
                SharedString::from(strings.hosts_no_match),
                Some(SharedString::from(ux.hosts_no_match_hint)),
                clear.into_any_element(),
            );
        }
        let all = components::button_sized(
            strings.hosts_view_all,
            // An empty group offers a new host beside it.
            if matches!(self.hosts.section(), HomeSection::Group(_)) {
                Variant::Ghost
            } else {
                Variant::Secondary
            },
            components::ButtonSize::Compact,
            metrics,
        );
        match self.hosts.section() {
            HomeSection::Recent => note(
                "hosts.recent.empty",
                Icon::Clock,
                SharedString::from(strings.hosts_recent_empty),
                None,
                all.id("hosts.recent.all")
                    .debug_selector(|| "hosts.recent.all".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.show_home_section(HomeSection::All, cx);
                    }))
                    .into_any_element(),
            ),
            HomeSection::Favorites => note(
                "hosts.favorites.empty",
                Icon::Star,
                SharedString::from(ux.home_favorites_empty),
                Some(SharedString::from(ux.home_favorites_empty_hint)),
                all.id("hosts.favorites.all")
                    .debug_selector(|| "hosts.favorites.all".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.show_home_section(HomeSection::All, cx);
                    }))
                    .into_any_element(),
            ),
            HomeSection::Group(_) => note(
                "hosts.group.empty",
                Icon::Folder,
                SharedString::from(ux.hosts_group_empty_body),
                None,
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        components::icon_label_button(
                            Icon::Plus,
                            strings.primary_hosts,
                            Variant::Ghost,
                            metrics,
                        )
                        .h(metrics.compact_control_height())
                        .id("hosts.group.new_host")
                        .debug_selector(|| "hosts.group.new_host".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.open_create_host(cx);
                            },
                        )),
                    )
                    .child(
                        all.id("hosts.group.all")
                            .debug_selector(|| "hosts.group.all".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.show_home_section(HomeSection::All, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            HomeSection::All | HomeSection::Vault => note(
                "hosts.group.empty",
                Icon::Folder,
                SharedString::from(strings.hosts_no_match),
                None,
                all.id("hosts.group.all")
                    .debug_selector(|| "hosts.group.all".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.show_home_section(HomeSection::All, cx);
                    }))
                    .into_any_element(),
            ),
        }
    }

    /// The welcome of a book with no record: what goes here, the one main way to get a
    /// host, and the other ways to start as a plain list - quick connect, an SSH
    /// configuration, other clients, a WebDAV pull, the local terminal and a backup (R4).
    ///
    /// It stands in the middle of the room the list would take, and scrolls where a
    /// short window has less room than it needs.
    fn home_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let backup = copy::backup_for(self.workspace.locale());
        let import_words = copy::import_for(self.workspace.locale());
        let shortcut = self.secondary_key_label("n");

        let words = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .max_w(metrics.scale(WELCOME_WORDS_MAX_WIDTH))
            .child(
                div()
                    .text_center()
                    .text_size(metrics.heading_size())
                    .font_weight(metrics.title_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "empty.state.title".to_owned())
                    .child(ux.home_welcome_title),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_center()
                    .text_size(metrics.body_size())
                    .line_height(gpui::relative(1.55))
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "empty.state.body".to_owned())
                    .child(ux.home_welcome_body),
            );
        let new_host = components::icon_label_button(
            Icon::Plus,
            strings.primary_hosts,
            Variant::Primary,
            metrics,
        )
        .h(metrics.large_control_height())
        .px(metrics.space(spacing::WIDE))
        .child(components::kbd_on_primary(shortcut, metrics))
        .id("hosts.empty.new")
        .debug_selector(|| "hosts.empty.new".to_owned())
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.open_create_host(cx);
        }));

        let ways = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(metrics.scale(WELCOME_WAYS_MAX_WIDTH))
            .child(
                start_row(
                    "hosts.empty.quick".to_owned(),
                    Icon::ArrowRight,
                    ux.home_more_quick,
                    ux.home_more_quick_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_quick_connect(window, cx);
                })),
            )
            .child(
                start_row(
                    "hosts.import.open".to_owned(),
                    Icon::Import,
                    ux.home_import,
                    ux.home_more_import_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_import(cx);
                })),
            )
            // Another client's saved sessions, and the data of another device (R4).
            .child(
                start_row(
                    "hosts.empty.clients".to_owned(),
                    Icon::Import,
                    import_words.home_clients,
                    import_words.home_clients_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_client_import(cx);
                })),
            )
            .child(
                start_row(
                    "hosts.empty.pull".to_owned(),
                    Icon::Download,
                    import_words.home_pull,
                    import_words.home_pull_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.pull_from_home(window, cx);
                })),
            )
            .child(
                start_row(
                    "hosts.empty.local".to_owned(),
                    Icon::Terminal,
                    ux.home_local_button,
                    ux.home_local_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    let choice = this.workspace.shell_choice();
                    this.launch_choice(choice, window, cx);
                })),
            )
            // A new machine with a backup elsewhere starts here: the file chooser, then
            // the same preview the settings page shows (R5, R6).
            .child(
                start_row(
                    "hosts.empty.restore".to_owned(),
                    Icon::FolderOpen,
                    backup.home_restore,
                    ux.home_more_restore_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.choose_backup_import(cx);
                })),
            );
        let welcome = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .my_auto()
            .gap(metrics.space(spacing::LOOSE))
            .py(metrics.space(spacing::BASE))
            .debug_selector(|| "hosts.empty".to_owned())
            .child(words)
            .child(new_host)
            .child(ways);
        div()
            .id("hosts.empty.scroll")
            .debug_selector(|| "hosts.empty.scroll".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .child(theme::enter(
                welcome,
                "hosts.empty.enter",
                theme::Enter::Rise,
            ))
            .into_any_element()
    }

    /// The height of one row of the list: two lines of text, and at the tightest density
    /// still some air between one tile and the next.
    fn host_row_height(&self) -> Pixels {
        let metrics = self.metrics();
        metrics
            .two_line_row_height()
            .max(metrics.scale(super::HOST_AVATAR_SIZE) + metrics.space(spacing::NARROW))
    }

    /// Only build elements for visible lines. The callback holds a snapshot of
    /// the display values and a weak handle for actions.
    fn hosts_virtual_list(&self, rows: Rc<Vec<SnapshotRow>>, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.metrics();
        let ux = copy::ux();
        let weak = cx.entity().downgrade();
        let row_height = self.host_row_height();
        let columns = self.hosts_columns();
        let grid_mode = self.hosts_grid_mode();
        // How many lines one frame is asked to build is recorded, not asserted: the list
        // is the thing that decides which are visible, and this is what it decided.
        let drawn = self.hosts_rows_drawn.clone();
        // The recent view names its rows after the connection that put them there, and
        // every other view names them after the host; both are the host's number in the
        // list, so a test can read either without knowing the layout.
        let prefix = if self.hosts.view() == HostView::Recent {
            "hosts.recent"
        } else {
            "hosts.row"
        };
        let min_list_height = if self.viewport_height < metrics.scale(SHORT_HEIGHT) {
            entry_line_height_for(row_height, columns, metrics) * 2.0
        } else {
            px(0.0)
        };
        let search_query = SharedString::from(self.hosts.search().trim().to_owned());
        let lines = rows.len().div_ceil(columns);
        uniform_list("hosts.rows", lines, move |range, _window, _cx| {
            drawn.set(drawn.get().max(range.len()));
            rows.chunks(columns)
                .skip(range.start)
                .take(range.len())
                .map(|line| {
                    let cells = line.iter().map(|row| {
                        record::saved_record(
                            row,
                            &weak,
                            row_height,
                            prefix,
                            search_query.as_ref(),
                            grid_mode,
                            metrics,
                            ux,
                        )
                        .into_any_element()
                    });
                    entry_line(cells, columns, row_height, metrics)
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(self.hosts_scroll.clone())
        .flex_1()
        .min_h(min_list_height)
        .min_w_0()
        .debug_selector(|| "hosts.rows".to_owned())
        .into_any_element()
    }

    /// Reads every row of the list once, for the frame about to be drawn.
    fn host_rows_snapshot(&self, list: &HostList) -> Rc<Vec<SnapshotRow>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let cursor = self.active_hosts_cursor();
        let enter = self.home_enter_target(list);
        let phrase = Some(self.hosts.search().trim().to_lowercase()).filter(|p| !p.is_empty());
        let menu = self.host_menu.map(|(id, _)| id);
        let mut rows = Vec::with_capacity(list.len());
        // The book stores ordered slices. Index borrowed values once per frame
        // so sorting or scrolling a long list never looks up each ID by a full
        // scan, and an edit or reload cannot leave a stale index behind.
        let hosts_by_id: HashMap<_, _> = self.book.hosts().iter().map(|h| (h.id(), h)).collect();
        let connections_by_id: HashMap<_, _> = self
            .book
            .connections()
            .iter()
            .map(|record| (record.id(), record))
            .collect();
        let recent_by_id: HashMap<_, _> = self
            .book
            .recents()
            .iter()
            .map(|entry| (entry.host(), *entry))
            .collect();
        let favorites: HashSet<_> = self.book.favorites().iter().copied().collect();
        let monograms = self.monograms_cached();
        let monogram = |id: HostId, name: &str| {
            SharedString::from(
                monograms
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| crate::app::monogram::initials(name)),
            )
        };
        let mut hosts = 0usize;
        let mut connections = 0usize;
        for row in list.rows() {
            match row {
                HostListRow::Host(host) => {
                    let Some(&saved) = hosts_by_id.get(&host.id) else {
                        continue;
                    };
                    let recent = recent_by_id.get(&host.id);
                    let effective = shellune_core::resolve_effective_host(
                        saved,
                        &self.groups,
                        shellune_core::GlobalHostDefaults::default(),
                    );
                    rows.push(SnapshotRow {
                        protocol: ProtocolKind::Ssh,
                        id: host.id,
                        number: hosts,
                        name: SharedString::from(saved.name().to_owned()),
                        monogram: monogram(host.id, saved.name()),
                        color: saved.color(),
                        notes: saved
                            .notes()
                            .map(|notes| SharedString::from(notes.to_owned())),
                        platform: self
                            .host_platform(host.id)
                            .map(|id| SharedString::from(id.to_owned())),
                        target: SharedString::from(self.saved_ssh_target(saved)),
                        found_by: phrase.as_deref().and_then(|phrase| {
                            let user = effective.user.as_deref().unwrap_or(saved.user());
                            let shown = [saved.name(), saved.address(), user];
                            found_by(phrase, &shown, saved.group_text(), saved.tags())
                        }),
                        open: self.host_is_open(host.id),
                        last: recent.map(|recent| {
                            SharedString::from(copy::relative_time(
                                recent.last_connected_unix(),
                                now,
                                copy::Locale::current(),
                            ))
                        }),
                        last_exact: recent.map(|recent| {
                            SharedString::from(format!(
                                "{} {} · {} {}",
                                self.strings().host_last_connected,
                                format_unix(recent.last_connected_unix()),
                                recent.connections(),
                                self.strings().host_connection_count
                            ))
                        }),
                        selected: self.hosts.selected().contains(host.id),
                        cursor: cursor == Some(host.id),
                        action_focus: (cursor == Some(host.id))
                            .then(|| self.host_action_focus.clone()),
                        menu_open: menu == Some(host.id),
                        enter: enter == Some(host.id),
                        selecting: !self.hosts.selected().is_empty(),
                        favorite: favorites.contains(&host.id),
                        key_missing: effective
                            .identity_file
                            .as_deref()
                            .filter(|path| self.key_presence.missing(path))
                            .map(|path| {
                                let backup = copy::backup_for(self.workspace.locale());
                                (
                                    SharedString::from(backup.host_key_missing),
                                    SharedString::from(copy::fill(
                                        backup.host_key_missing_tip,
                                        &[("path", path)],
                                    )),
                                )
                            }),
                        vault_missing: effective
                            .managed_key_id
                            .filter(|id| self.security_vault_key_missing(*id))
                            .map(|_| {
                                let security = copy::security_for(self.workspace.locale());
                                (
                                    SharedString::from(security.vault_key_missing_chip),
                                    SharedString::from(security.vault_key_missing_tip),
                                )
                            })
                            .or_else(|| {
                                effective
                                    .credential_id
                                    .filter(|id| self.security_vault_credential_missing(*id))
                                    .map(|_| {
                                        let security = copy::security_for(self.workspace.locale());
                                        (
                                            SharedString::from(
                                                security.vault_credential_missing_chip,
                                            ),
                                            SharedString::from(
                                                security.vault_credential_missing_tip,
                                            ),
                                        )
                                    })
                            }),
                        ask_on_connect: crate::app::hosts::host_credential_missing(
                            &effective.apply_to(saved).unwrap_or_else(|_| saved.clone()),
                        ),
                    });
                    hosts += 1;
                }
                HostListRow::Connection(row) => {
                    let Some(&saved) = connections_by_id.get(&row.id) else {
                        continue;
                    };
                    let recent = recent_by_id.get(&row.id);
                    rows.push(SnapshotRow {
                        platform: None,
                        key_missing: None,
                        id: row.id,
                        number: connections,
                        name: SharedString::from(saved.name().to_owned()),
                        monogram: monogram(row.id, saved.name()),
                        color: None,
                        notes: None,
                        protocol: saved.protocol(),
                        target: SharedString::from(self.record_target(saved)),
                        found_by: phrase.as_deref().and_then(|phrase| {
                            let target = saved.target();
                            let shown = [saved.name(), saved.protocol().label(), &target];
                            found_by(phrase, &shown, saved.group_text(), saved.tags())
                        }),
                        open: self.record_is_open(row.id),
                        last: recent.map(|recent| {
                            SharedString::from(copy::relative_time(
                                recent.last_connected_unix(),
                                now,
                                copy::Locale::current(),
                            ))
                        }),
                        last_exact: recent.map(|recent| {
                            SharedString::from(format!(
                                "{} {} · {} {}",
                                self.strings().host_last_connected,
                                format_unix(recent.last_connected_unix()),
                                recent.connections(),
                                self.strings().host_connection_count
                            ))
                        }),
                        cursor: cursor == Some(row.id),
                        action_focus: (cursor == Some(row.id))
                            .then(|| self.host_action_focus.clone()),
                        menu_open: menu == Some(row.id),
                        enter: enter == Some(row.id),
                        favorite: favorites.contains(&row.id),
                        selected: self.hosts.selected().contains(row.id),
                        selecting: !self.hosts.selected().is_empty(),
                        vault_missing: saved
                            .credential_id()
                            .filter(|id| self.security_vault_credential_missing(*id))
                            .map(|_| {
                                let security = copy::security_for(self.workspace.locale());
                                (
                                    SharedString::from(security.vault_credential_missing_chip),
                                    SharedString::from(security.vault_credential_missing_tip),
                                )
                            }),
                        ask_on_connect: crate::app::hosts::record_credential_missing(saved),
                    });
                    connections += 1;
                }
            }
        }
        Rc::new(rows)
    }

    /// The tooltip one visible row carries, for the hover-notes test (R1).
    #[cfg(test)]
    pub(crate) fn host_row_tooltip_for_test(&self, id: HostId) -> Option<String> {
        let list = self
            .hosts
            .list(&self.book, &self.groups, &|id| self.record_is_open(id));
        let rows = self.host_rows_snapshot(&list);
        rows.iter()
            .find(|row| row.id == id)
            .map(record::row_tooltip)
    }

    // -----------------------------------------------------------------------
    // The group dialog
    // -----------------------------------------------------------------------

    /// Creating, renaming, moving into and deleting a group, as one dialog.
    ///
    /// Deleting asks for a destination first: the hosts move, they are never deleted with
    /// the group (R18).
    /// Where the hosts of a move or a deleted group go: "no group", every group with
    /// how much it holds, and the typed path as a new group when none has it.
    ///
    /// The field above filters the list and holds the answer: a click on a row writes
    /// that row's path into it, and a path nobody saved yet is offered as a new group.
    /// While the field holds a saved path or nothing, the whole list stays in view with
    /// that row marked, so the choice can still be changed with one click.
    fn group_destination_picker(
        &self,
        text: &str,
        action: &GroupAction,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let typed = text.trim().to_owned();
        let all = crate::app::hosts::drawn_paths(&self.book, &self.groups);
        // A group being deleted cannot take its own hosts, nor can anything inside it.
        let allowed = |path: &GroupPath| match action {
            GroupAction::Delete(gone) => !path.starts_with(gone),
            _ => true,
        };
        let exact = all
            .iter()
            .any(|path| path.to_canonical().eq_ignore_ascii_case(&typed));
        let paths: Vec<GroupPath> = if typed.is_empty() || exact {
            all.into_iter().filter(|path| allowed(path)).collect()
        } else {
            crate::app::hosts::filtered_group_paths(&self.book, &self.groups, &typed)
                .into_iter()
                .filter(|path| allowed(path))
                .collect()
        };
        let row_height = metrics.compact_control_height();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let row = |id: String,
                   icon: Icon,
                   label: String,
                   marks: Vec<std::ops::Range<usize>>,
                   count: Option<usize>,
                   chosen: bool,
                   value: String,
                   cx: &mut Context<Self>| {
            let selector = id.clone();
            div()
                .id(SharedString::from(id))
                .debug_selector(move || selector.clone())
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .h(row_height)
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .cursor_pointer()
                .when(chosen, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
                .when(!chosen, |row| row.hover(move |style| style.bg(hover)))
                .child(icons::icon(
                    icon,
                    metrics.small_icon_size(),
                    theme::swatch(if chosen {
                        palette::ACCENT
                    } else {
                        palette::TEXT_MUTED
                    }),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(if chosen {
                            palette::ACCENT_ON_TINT
                        } else {
                            palette::TEXT_PRIMARY
                        }))
                        .child(components::highlighted_text(label, marks)),
                )
                .children(count.map(|count| {
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(count.to_string()))
                }))
                .when(chosen, |row| {
                    row.child(icons::icon(
                        Icon::Check,
                        metrics.small_icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if let Some(field) = this.group_destination_field.clone() {
                        let value = value.clone();
                        field.update(cx, |field, cx| field.set_text(value, cx));
                    }
                    cx.notify();
                }))
        };

        let mut list = div()
            .id("hosts.group.dest.list")
            .flex()
            .flex_col()
            .gap(px(components::HAIRLINE_WIDTH))
            .w_full()
            .p(metrics.space(spacing::HAIRLINE))
            .max_h(row_height * 6.5)
            .overflow_y_scroll()
            .track_scroll(&self.group_picker_scroll);
        if typed.is_empty() || exact {
            list = list.child(row(
                "hosts.group.dest.none".to_owned(),
                Icon::Close,
                ux.hosts_move_none_row.to_owned(),
                Vec::new(),
                None,
                typed.is_empty(),
                String::new(),
                cx,
            ));
        }
        let searching = !typed.is_empty() && !exact;
        for (index, path) in paths.iter().enumerate() {
            let label = path.to_canonical();
            let marks = if searching {
                crate::app::palette::highlights(&label, &typed)
            } else {
                Vec::new()
            };
            let chosen = label.eq_ignore_ascii_case(&typed);
            list = list.child(row(
                format!("hosts.group.dest.{index}"),
                Icon::Folder,
                label.clone(),
                marks,
                Some(crate::app::hosts::records_under(&self.book, path)),
                chosen,
                label,
                cx,
            ));
        }
        if searching && GroupPath::parse(&typed).is_ok() {
            list = list.child(row(
                "hosts.group.dest.new".to_owned(),
                Icon::Plus,
                copy::fill(ux.hosts_group_picker_create, &[("name", &typed)]),
                Vec::new(),
                None,
                true,
                typed.clone(),
                cx,
            ));
        }
        div()
            .relative()
            .w_full()
            .rounded(metrics.radius_medium())
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(list)
            .child(crate::app::scrollbar::bar(
                "hosts.group.dest.scrollbar",
                self.group_picker_scroll.clone(),
            ))
    }

    pub(super) fn group_dialog_overlay(
        &self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let editor = self.hosts.group_editor()?;
        let metrics = self.metrics();
        let ux = copy::ux();
        let strings = self.strings();
        let action = editor.action().clone();
        let selector = action.debug_selector();
        let title = match &action {
            GroupAction::Create => ux.hosts_group_new.to_owned(),
            GroupAction::CreateUnder(_) => ux.hosts_group_new_subgroup.to_owned(),
            GroupAction::Rename(_) => ux.hosts_group_rename.to_owned(),
            GroupAction::Move => copy::fill(
                ux.hosts_move_title,
                &[("count", &self.hosts.selected_count().to_string())],
            ),
            GroupAction::MoveSingle(id) => {
                let name = self
                    .book
                    .connection(*id)
                    .map(|record| record.name().to_owned())
                    .unwrap_or_default();
                copy::fill(ux.hosts_move_single_title, &[("name", &name)])
            }
            GroupAction::Delete(path) => {
                format!("{} “{}”", ux.hosts_group_delete, path.to_canonical())
            }
        };
        let (header, subtitle) =
            self.modal_header(title, None, "hosts.group.close", cx, |this, cx| {
                this.close_group_dialog(cx);
            });

        // Moving and deleting ask one thing: where the hosts go. The dialog is a picker
        // for that - a search over the groups that also takes a new path - and nothing
        // else; the name field the other two actions need would only be a second box
        // to wonder about.
        let choosing = matches!(
            action,
            GroupAction::Delete(_) | GroupAction::Move | GroupAction::MoveSingle(_)
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .debug_selector(move || selector.to_owned());
        if !choosing {
            body = body.child(
                components::field_row(ux.hosts_group_name_label, metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "hosts.group.name".to_owned())
                        .children(self.group_name_field.clone()),
                ),
            );
        }
        if let GroupAction::Delete(path) = &action {
            // Every connection the group holds: the servers and the desktop or serial
            // records, which move with it.
            let held = self.book.hosts_under_group(path).len()
                + self.book.connections_under_group(path).len();
            body = body.child(
                div()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "hosts.group.body".to_owned())
                    .child(SharedString::from(copy::fill(
                        ux.hosts_group_delete_body,
                        &[("count", &held.to_string())],
                    ))),
            );
        }
        if choosing {
            body = body
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "hosts.group.destination".to_owned())
                        .children(self.group_destination_field.clone()),
                )
                .child(self.group_destination_picker(editor.destination(), &action, cx));
        }
        if let Some(banner) = self.data_guard_banner("hosts.group.guard", cx) {
            body = body.child(banner);
        }
        if let Some(reason) = editor.error() {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "hosts.group.error".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(reason.to_owned())),
            );
        }
        // The answer names where the hosts go, so the button is read as the outcome.
        let confirm: SharedString = match &action {
            GroupAction::Create | GroupAction::CreateUnder(_) => {
                ux.hosts_group_create_action.into()
            }
            GroupAction::Rename(_) => ux.hosts_group_rename_action.into(),
            GroupAction::Move | GroupAction::MoveSingle(_) => {
                let target = editor.destination().trim();
                if target.is_empty() {
                    ux.hosts_move_ungrouped_action.into()
                } else {
                    copy::fill(ux.hosts_group_move_action, &[("name", target)]).into()
                }
            }
            GroupAction::Delete(_) => ux.hosts_group_delete_action.into(),
        };
        // The shared dialog foot: a hairline over it, the actions on the right and the
        // answer last. Deleting a group cannot be taken back, so that answer is the
        // danger button rather than the primary one (R5, R6).
        let confirm_variant = if matches!(action, GroupAction::Delete(_)) {
            Variant::Destructive
        } else {
            Variant::Primary
        };
        let footer = components::modal_footer(metrics)
            .child(
                components::dialog_button(strings.host_cancel, Variant::Soft, metrics)
                    .h(metrics.control_height())
                    .id("hosts.group.cancel")
                    .debug_selector(|| "hosts.group.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_group_dialog(cx);
                    })),
            )
            .child(
                components::dialog_button(confirm, confirm_variant, metrics)
                    .h(metrics.control_height())
                    .id("hosts.group.confirm")
                    .debug_selector(|| "hosts.group.confirm".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.confirm_group_dialog(cx);
                    })),
            );

        Some(self.modal(
            window,
            "hosts.group.dialog",
            460.0,
            ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(footer),
            },
        ))
    }
}

/// One virtualized group row inside `hosts.groups.list` (R9, R10, ADR-6).
///
/// What every row of the sidebar's group list shares.
#[derive(Clone, Copy)]
struct GroupRowLayout {
    height: Pixels,
    /// Whether a leaf keeps the chevron's column because some row has one.
    reserve_chevron: bool,
}

/// Carries no `FocusHandle` of its own: focus lives on the single container
/// `group_list_focus`. The row that holds the keys gets `more_focus` for its "⋯", which
/// keeps focus handles `O(1)` at any tree size.
#[allow(clippy::too_many_arguments)]
fn group_tree_row_element(
    group: &SidebarGroupRow,
    number: usize,
    section: &HomeSection,
    more_focus: Option<&FocusHandle>,
    menu_open: bool,
    layout: GroupRowLayout,
    query: &str,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let GroupRowLayout {
        height: row_height,
        reserve_chevron,
    } = layout;
    let path = group.path.clone();
    let chosen = matches!(section, HomeSection::Group(shown) if *shown == path);
    let label = if group.show_full_path {
        path.to_canonical()
    } else {
        path.segments().last().cloned().unwrap_or_default()
    };
    let chevron = if group.expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let toggle_path = path.clone();
    let pick_path = path.clone();
    let more_path = path.clone();
    let menu_path = path;
    let toggle_weak = weak.clone();
    let pick_weak = weak.clone();
    let more_weak = weak.clone();
    let menu_weak = weak.clone();
    let drag_path = group.path.clone();
    let drag_label = SharedString::from(label.clone());
    let drop_path = group.path.clone();
    let can_drop_path = group.path.clone();
    let hover_path = group.path.clone();
    let drop_weak = weak.clone();
    let ring = theme::swatch(palette::FOCUS_RING);
    let is_focused = more_focus.is_some();
    let more = components::icon_only_button(Icon::More, metrics)
        .id(SharedString::from(format!("hosts.tree.{number}.more")))
        .debug_selector(move || format!("hosts.tree.{number}.more"))
        .tooltip(components::tooltip(copy::ux().home_card_more))
        .on_click(move |event: &gpui::ClickEvent, window, cx| {
            cx.stop_propagation();
            let _ = more_weak.update(cx, |this, cx| {
                this.open_group_menu(more_path.clone(), event.position(), window, cx);
            });
        });
    let more = match more_focus {
        Some(focus) => components::tab_button(more).track_focus(focus),
        None => more,
    };
    let more = components::RevealedActions::new(
        format!("hosts.tree.{number}.actions"),
        GROUP_ROW,
        components::Attention {
            selected: false,
            cursor: is_focused,
            menu_open,
        },
        div().child(more),
    );
    let toggle = if group.has_children {
        components::icon_only_button(chevron, metrics)
            .id(SharedString::from(format!("hosts.tree.{number}.toggle")))
            .debug_selector(move || format!("hosts.tree.{number}.toggle"))
            .tooltip(components::tooltip(if group.expanded {
                copy::ux().batch_output_collapse
            } else {
                copy::ux().batch_output_expand
            }))
            .on_click(move |_event, _window, cx| {
                cx.stop_propagation();
                let _ = toggle_weak.update(cx, |this, cx| {
                    this.toggle_group_row(&toggle_path, cx);
                });
            })
            .into_any_element()
            .into()
    } else if reserve_chevron {
        // A leaf beside a branch keeps the chevron's column, so the folders of one
        // level line up; a list with no branch at all reserves nothing and its folders
        // sit on the same edge as the entries above them.
        Some(
            div()
                .flex_none()
                .size(metrics.hit_target())
                .into_any_element(),
        )
    } else {
        None
    };
    let group_marks = if query.is_empty() {
        Vec::new()
    } else {
        crate::app::palette::highlights(&label, query)
    };
    let words = if group_marks.is_empty() {
        components::line_text(label)
    } else {
        #[cfg(test)]
        home_highlights::record(&label, &group_marks);
        components::highlighted_text(label, group_marks)
    };
    let item = components::sidebar_item_with(Icon::Folder, words, chosen, metrics)
        // The action keeps its room at the row's end, so showing it never moves the name.
        .pr(metrics.hit_target() + metrics.space(spacing::HALF));
    div()
        .id(SharedString::from(format!("hosts.tree.{number}")))
        .debug_selector(move || format!("hosts.tree.{number}"))
        .group(GROUP_ROW)
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::HALF))
        .h(row_height)
        .w_full()
        .min_w_0()
        .relative()
        .pl(metrics.scale(GROUP_INDENT * group.depth as f32))
        .border_1()
        .border_color(if is_focused { ring } else { theme::clear() })
        .rounded(metrics.radius_medium())
        .children(toggle)
        .child(item.flex_1())
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(metrics.space(spacing::HALF))
                .flex()
                .items_center()
                .child(more),
        )
        .on_click(move |_event, window, cx| {
            let _ = pick_weak.update(cx, |this, cx| {
                this.sidebar_keyboard_focus = false;
                this.focus_group_row(&pick_path, window, cx);
                this.show_home_section(HomeSection::Group(pick_path.clone()), cx);
            });
        })
        .on_mouse_down(
            gpui::MouseButton::Right,
            move |event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let _ = menu_weak.update(cx, |this, cx| {
                    this.remember_exact_focus(window, cx);
                    this.open_group_menu(menu_path.clone(), event.position, window, cx);
                });
            },
        )
        .on_drag(
            GroupDrag {
                path: drag_path,
                label: drag_label,
            },
            move |drag, _offset, _window, cx| {
                cx.new(|_| HostDragLabel {
                    name: drag.label.clone(),
                })
            },
        )
        .can_drop(move |value, _window, _app| {
            value.downcast_ref::<GroupDrag>().is_some_and(|drag| {
                drag.path != can_drop_path && drag.path.parent() == can_drop_path.parent()
            })
        })
        .drag_over::<GroupDrag>(move |style, drag, _window, _cx| {
            if drag.path != hover_path && drag.path.parent() == hover_path.parent() {
                style.bg(theme::swatch(palette::ACCENT_TINT))
            } else {
                style
            }
        })
        .on_drop(move |drag: &GroupDrag, _window, cx| {
            let _ = drop_weak.update(cx, |this, cx| {
                this.reorder_group_before(&drag.path, &drop_path, cx);
            });
        })
}

fn home_highlighted_line(text: SharedString, query: &str) -> gpui::StyledText {
    if query.is_empty() {
        return components::line_text(text);
    }
    let marks = crate::app::palette::highlights(text.as_ref(), query);
    if marks.is_empty() {
        components::line_text(text)
    } else {
        #[cfg(test)]
        home_highlights::record(text.as_ref(), &marks);
        components::highlighted_text(text, marks)
    }
}

/// One other way to start: an icon, a name and, quieter, what it does. The whole row is
/// the target, and nothing is drawn around it until it is pointed at (R4).
fn start_row(
    selector: String,
    icon: Icon,
    title: &'static str,
    hint: &'static str,
    metrics: Metrics,
) -> Stateful<Div> {
    components::tab_button(
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone()),
    )
    .flex()
    .items_center()
    .gap(metrics.space(spacing::SNUG))
    .w_full()
    .min_w_0()
    .h(metrics.control_height())
    .px(metrics.space(spacing::SNUG))
    .rounded(metrics.radius_medium())
    .cursor_pointer()
    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
    .child(
        icons::icon(
            icon,
            metrics.icon_size(),
            theme::swatch(palette::TEXT_MUTED),
        )
        .flex_none(),
    )
    .child(
        div()
            .flex_none()
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .child(components::line_text(title)),
    )
    .child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_right()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(components::line_text(hint)),
    )
}

/// Records search highlight spans shaped by the home page during tests.
#[cfg(test)]
pub(crate) mod home_highlights {
    use std::cell::RefCell;

    type HighlightEntry = (bool, String, Vec<std::ops::Range<usize>>);

    thread_local! {
        static DRAWN: RefCell<Vec<HighlightEntry>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn record(text: &str, ranges: &[std::ops::Range<usize>]) {
        if !ranges.is_empty() {
            DRAWN.with(|drawn| {
                drawn
                    .borrow_mut()
                    .push((false, text.to_owned(), ranges.to_vec()));
            });
        }
    }

    pub(super) fn record_tag(text: &str, ranges: &[std::ops::Range<usize>]) {
        if !ranges.is_empty() {
            DRAWN.with(|drawn| {
                drawn
                    .borrow_mut()
                    .push((true, text.to_owned(), ranges.to_vec()));
            });
        }
    }
}
