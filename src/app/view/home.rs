//! The hosts home (ADR-3): a sidebar of places, one toolbar with the page's only search,
//! and one virtualized list.
//!
//! The page is drawn from one row model (crate::app::hosts::HostList): the hosts and the
//! other connections the place, the search and the filters keep, flattened into rows that
//! name a HostId. The rows are drawn through gpui's uniform_list, which asks for the slice
//! it is about to show instead of the whole list, so five thousand saved hosts cost the
//! elements of the visible screen and nothing more (R18, ADR-8).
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

use std::hash::{BuildHasher, RandomState};
use std::rc::Rc;
use std::sync::LazyLock;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, IntoElement, Pixels, Point, SharedString, Stateful, WeakEntity,
    Window, div, px, uniform_list,
};
use shellune_core::{
    ConnectionRecord, GroupPath, HostConfig, HostId, ProxyConfig, Session, SessionId, SessionKind,
    SessionState, TelnetConfig,
};

use super::shell::ModalContent;
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy::{self, Strings, UxStrings};
use crate::app::hosts::{
    GroupAction, HomeSection, HostList, HostListRow, HostProtocolFilter, HostSessionChoice,
    HostSort, HostStatusFilter, HostView, QuickTarget, QuickTargetParse, QuickTargetRejectReason,
    SidebarGroupRow, all_host_tags, format_unix, parse_quick_target, parse_quick_target_detailed,
    ssh_address,
};
use crate::app::icons::{self, Icon};
use crate::app::nav::Destination;
use crate::app::remote::ChainDraft;
use crate::app::theme::{self, Elevated as _, Metrics, Tone, palette, radius, spacing};
use crate::app::view::ShelluneView;
use crate::app::workspace::SectionState;
use shellune_storage::HostBook;

/// How wide the sidebar is when it shows its words, before zoom.
pub(crate) const SIDEBAR_WIDTH: f32 = 220.0;

/// How wide the sidebar is when it is folded to its icons, before zoom.
pub(crate) const SIDEBAR_FOLDED_WIDTH: f32 = 56.0;

/// How many groups the sidebar needs before it offers to filter them.
const GROUP_LOCATOR_FROM: usize = 8;

/// How far one level of the group tree is indented, before zoom.
const GROUP_INDENT: f32 = 12.0;

/// The edge of a group's open/close chevron, before zoom.
const CHEVRON_SIZE: f32 = 18.0;

/// The hover group of a sidebar group row, which reveals the row's "⋯".
const GROUP_ROW: &str = "hosts-tree-row";

/// The window height below which the page scrolls as one column, before zoom.
pub(super) const SHORT_HEIGHT: f32 = 320.0;

/// Consistent room for either the connect or the switch action.
const ROW_ACTION_WIDTH: f32 = 84.0;

/// Below this width a row leaves out its group tag and its time, before zoom.
const ROW_META_MIN_WIDTH: f32 = 572.0;

/// The width of a row's group-tag column, before zoom. A longer tag ends in an ellipsis
/// inside it, so every row's tag starts and its time ends at the same x.
const ROW_TAG_WIDTH: f32 = 104.0;

/// The width of a row's last-connected column, before zoom: room for the longest
/// relative time ("59 min ago", "29 days ago") in either language.
const ROW_TIME_WIDTH: f32 = 88.0;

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

/// Wide-screen breakpoint above which Home expands its horizontal content cap (R1).
const HOME_WIDE_VIEWPORT: f32 = 1600.0;
/// Expanded content cap for Home list layout on wide screens (R1).
const CONTENT_WIDE_MAX_WIDTH: f32 = 1480.0;
/// Expanded content cap for Home grid layout on wide screens (R1).
const GRID_CONTENT_WIDE_MAX_WIDTH: f32 = 1680.0;

/// The widest the toolbar and the list become. Past it a wide window centres them
/// instead of pulling a row's name, facts and actions apart across the screen.
const CONTENT_MAX_WIDTH: f32 = 1080.0;

/// The widest the card grid becomes: a row keeps the narrower column, a grid of cards
/// takes the room a third column needs on a wide window.
const GRID_CONTENT_MAX_WIDTH: f32 = 1320.0;

/// The height of a row's tag pill, matching [`components::tag`], before zoom.
const TAG_HEIGHT: f32 = 20.0;

/// The hairlines above and below the list's panel: one device-independent pixel each,
/// unscaled like every hairline.
const PANEL_EDGES: f32 = 2.0;

/// A book smaller than this offers its other starting points under the list: with a
/// few hosts the page is mostly room, and the room is better spent on the next step.
const MORE_WAYS_BELOW: usize = 8;

/// The room, before zoom, the hosts page takes around its records: the title bar, the
/// toolbar, the page's heading and the line of other ways to start, with their gaps.
const HOME_FRAME_HEIGHT: f32 = 300.0;

/// The narrowest a starting-point tile becomes before the tiles wrap.
const MORE_TILE_MIN_WIDTH: f32 = 220.0;

/// The edge of the welcome's emblem and of the icon inside it.
const WELCOME_EMBLEM_SIZE: f32 = 64.0;
const WELCOME_EMBLEM_ICON_SIZE: f32 = 28.0;

/// The widest the welcome's words run before they wrap.
const WELCOME_WORDS_MAX_WIDTH: f32 = 460.0;

/// The widest the welcome's starting points spread: two tiles a row.
const WELCOME_TILES_MAX_WIDTH: f32 = 600.0;

/// How the hosts page lays out its records.
///
/// Cards are the default: a book is a set of places a person goes, and a card per
/// place - its tile, its name, its address and its facts - reads at a glance. Rows
/// are the dense choice for a long book on a small screen. Both are drawn by the same
/// builders, so every record keeps its actions, selectors and keys in either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostLayout {
    /// A responsive grid of cards.
    Grid,
    /// One dense row per record.
    List,
}

/// The height of one host card, before zoom: its padding, the tile beside the two
/// lines of name and address, a subtle divider, and the line of facts and actions under them.
const HOST_CARD_HEIGHT: f32 = 100.0;

/// The narrowest a card becomes before the grid drops a column, before zoom.
///
/// A card is read by its name and address first, and the footer carries the group, the
/// time, the warnings and the actions beside them. Below this width the address and the
/// footer both started truncating, so the default window shows two roomy cards a line
/// rather than three cramped ones; a third column needs a window about 1300 wide.
const HOST_CARD_MIN_WIDTH: f32 = 340.0;

/// The edge of a card's compact warning badge, in logical pixels before zoom.
const CARD_WARNING_SIZE: f32 = 22.0;

/// The edge of the drawing inside a card's warning badge, in logical pixels before zoom.
const CARD_WARNING_ICON: f32 = 12.0;

/// Compact icon target size inside a host card's header and footer, before zoom.
const CARD_TOOL_SIZE: f32 = 24.0;

/// Floor and ceiling widths for a group tag pill inside a card footer, before zoom, so
/// a tag truncates cleanly instead of collapsing to zero width or crowding out the time.
const CARD_TAG_MIN_WIDTH: f32 = 36.0;
const CARD_TAG_MAX_WIDTH: f32 = 88.0;

/// The hover group scoped to a host's avatar tile so hovering the card keeps the
/// avatar visible and only pointing directly at the tile offers the selection checkbox.
const AVATAR_SELECT_GROUP: &str = "host-avatar-select";

/// Character thresholds above which a card's title or target may truncate and benefits
/// from a hover tooltip; short cards stay unobscured.
const CARD_TOOLTIP_NAME_CHARS: usize = 18;
const CARD_TOOLTIP_TARGET_CHARS: usize = 24;

/// The room between two cards, across and down, before zoom.
const HOST_GRID_GAP: f32 = spacing::SNUG;

/// Each line holds a range of saved records. The variable-height direct
/// connection preview sits above the virtual list in both layouts.
fn grid_line(line: usize, count: usize, columns: usize) -> std::ops::Range<usize> {
    let start = line * columns;
    start..(start + columns).min(count)
}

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

/// One row of the list, as the window draws it.
enum SnapshotRow {
    /// A saved host.
    Host(HostRowView),
    /// A saved connection of another protocol.
    Connection(ConnectionRowView),
}

/// One connection of another protocol, with what its row shows (R2, R11, R18).
///
/// Participates in Home multi-select alongside SSH hosts so mixed-protocol selections
/// can move groups and batch-delete cleanly.
struct ConnectionRowView {
    id: HostId,
    /// The row's number among the connection rows, for its selector.
    number: usize,
    name: SharedString,
    /// The letters its tile is drawn with (see [`crate::app::monogram`]).
    monogram: SharedString,
    /// The protocol, as the tag beside the name says it.
    protocol: SharedString,
    target: SharedString,
    group: Option<SharedString>,
    /// Whether this window already holds a running session for the record.
    open: bool,
    /// Relative time of the most recent connection, when reached and shown.
    last: Option<SharedString>,
    /// Exact timestamp and count of connections, for the hover tooltip.
    last_exact: Option<SharedString>,
    /// Whether the keyboard cursor is on this row.
    cursor: bool,
    /// Whether Enter in the search opens this row: it is the search's first match and
    /// the arrows have not chosen another (see [`ShelluneView::home_enter_target`]).
    enter: bool,
    /// Whether the record is marked as a favourite (R1).
    favorite: bool,
    /// Which of the tag and time columns the list draws (see [`MetaColumns`]).
    show_meta: MetaColumns,
    /// Whether this record is currently selected for batch operations (R11).
    selected: bool,
    /// Whether any record is currently selected (keeps checkboxes visible while picking).
    selecting: bool,
    /// Warning chip and tooltip when a bound vault credential is missing.
    vault_missing: Option<(SharedString, SharedString)>,
    /// Warning chip and tooltip when no credential is stored at all, as for a
    /// connection an import brought in without its password (R4).
    credential_missing: Option<(SharedString, SharedString)>,
}

/// One host of the list, with what its row shows.
///
/// The values are read once per frame from the book: the row builder inside the
/// uniform list cannot borrow the view, so what a row shows is prepared with the list
/// it belongs to.
struct HostRowView {
    /// The host, by identifier.
    id: HostId,
    /// The host's number among the host rows of this list, for its selector.
    number: usize,
    /// The display name.
    name: SharedString,
    /// The letters its tile is drawn with (see [`crate::app::monogram`]).
    monogram: SharedString,
    /// The operating system its tile shows instead, when it is known and shown.
    platform: Option<SharedString>,
    /// What a connection would dial.
    target: SharedString,
    /// The group the host is in, when it is in one and the row has room for it.
    group: Option<SharedString>,
    /// Multi-tags attached to this SSH host (R6).
    tags: Vec<SharedString>,
    /// Whether this window already has a session to it.
    open: bool,
    /// When the book last recorded a connection to it, said relatively ("3 hours ago"),
    /// when it ever did and the row has room for it.
    last: Option<SharedString>,
    /// The exact stamp of that connection and how many there were, for the hover.
    last_exact: Option<SharedString>,
    /// Whether the user picked it.
    selected: bool,
    /// Whether the keyboard cursor is on this row.
    cursor: bool,
    /// Whether Enter in the search opens this row (see [`ConnectionRowView::enter`]).
    enter: bool,
    /// Which of the tag and time columns the list draws (see [`MetaColumns`]).
    show_meta: MetaColumns,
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
    /// Warning chip and tooltip when the host keeps no way to sign in at all, as for a
    /// host an import brought in without a key (R4).
    credential_missing: Option<(SharedString, SharedString)>,
}

/// Which of a row's quiet columns the list draws.
///
/// A column is drawn in every row or in none, so the tags and times of the rows that
/// have them line up. It is left out of the whole list when the window is too narrow
/// for it, or when no row in the list has anything to put in it: a book without groups
/// or a fresh import should give that room to the names rather than to two empty
/// columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MetaColumns {
    /// The group-tag column.
    tag: bool,
    /// The last-connected column.
    time: bool,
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

    fn saved_ssh(host: &HostConfig, book: &HostBook) -> Option<Self> {
        if host.jumps().is_empty() {
            return Some(Self {
                hops: vec![SshHop::snapshot(host)],
                proxy: host.proxy().cloned(),
                endpoint: None,
            });
        }
        let hosts = jump_hosts(host.jumps(), book)?;
        Self::ssh(&ChainDraft::prepare(&hosts, host))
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

    fn saved(record: &ConnectionRecord, book: &HostBook) -> Option<Self> {
        match record {
            ConnectionRecord::Ssh(host) => Self::saved_ssh(host, book),
            ConnectionRecord::Telnet(config) if !config.jumps().is_empty() => {
                // Telnet prepends its jumps to the last hop's own list, and can
                // override the proxy. Resolve the same copy the dialler uses.
                let hosts = jump_hosts(config.jumps(), book)?;
                let (hosts, last) = crate::app::telnet::jump_chain(config, &hosts)?;
                let target = hosts.iter().find(|host| host.id() == last)?;
                Self::telnet(config, Some(&ChainDraft::prepare(&hosts, target)))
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

    fn matches(&self, record: &ConnectionRecord, book: &HostBook) -> bool {
        !matches!(record, ConnectionRecord::Rdp(config) if config.user().is_none())
            && Self::saved(record, book).as_ref() == Some(self)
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
fn jump_hosts(jumps: &[HostId], book: &HostBook) -> Option<Vec<HostConfig>> {
    let mut pending = jumps.to_vec();
    let mut seen = std::collections::HashSet::new();
    let mut hosts = Vec::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            let host = book.host(id)?;
            pending.extend_from_slice(host.jumps());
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
        if host.jumps().is_empty() && host.proxy().is_none() && host.proxy_command().is_none() {
            return ssh_address(host);
        }
        ResumeIdentity::saved_ssh(host, &self.book)
            .map(|route| route.target(self.workspace.locale()))
            .unwrap_or_else(|| format!("? → {}", host.target()))
    }

    /// Name-only controls need the same cue as the full route.
    pub(super) fn saved_ssh_name(&self, host: &HostConfig) -> String {
        let name = host.name().to_owned();
        if (!host.jumps().is_empty() || host.proxy_command().is_some())
            && let Some(route) = ResumeIdentity::saved_ssh(host, &self.book)
        {
            return route.identify_proxy_host(name);
        }
        name
    }

    pub(super) fn record_target(&self, record: &ConnectionRecord) -> String {
        match record {
            ConnectionRecord::Ssh(host) => self.saved_ssh_target(host),
            ConnectionRecord::Serial(config) => config.target(),
            _ => ResumeIdentity::saved(record, &self.book)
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
        let saved = ResumeIdentity::saved_ssh(self.book.host(id)?, &self.book)?;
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
                    | ConnectionRecord::Vnc(_) => pane
                        .resume
                        .as_ref()
                        .is_some_and(|identity| identity.matches(&record, &self.book)),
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
        self.workspace
            .session(id)
            .is_some_and(|session| self.matches_saved_target(host_id, session))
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
        if !self.record_is_open(id) {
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
                self.tab_list_scroll.scroll_to_item(0);
                window.focus(&self.tab_list_focus);
                cx.notify();
            }
        }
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
                self.tab_list_scroll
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
                .min(viewport.width - metrics.scale(spacing::WIDE)))
            .child(
                div()
                    .p(metrics.scale(spacing::TIGHT))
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
            .child(options.track_scroll(&self.tab_list_scroll))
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
                .track_focus(&self.tab_list_focus)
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

    /// Whether the unified left sidebar is folded to its icon rail or hidden (R2).
    #[must_use]
    pub fn home_sidebar_folded(&self) -> bool {
        self.workbench_left_effective_mode() != crate::app::workbench::WorkbenchLeftMode::Expanded
    }

    /// The widest the page's column is drawn: the grid of cards takes a wider one than
    /// a list of rows, and wide viewports (`>= 1600px`) expand cleanly instead of wasting
    /// horizontal gutters (R1).
    fn content_max_width(&self) -> f32 {
        let wide = self.viewport_width >= self.metrics().scale(HOME_WIDE_VIEWPORT);
        match (self.host_layout, wide) {
            (HostLayout::Grid, true) => GRID_CONTENT_WIDE_MAX_WIDTH,
            (HostLayout::Grid, false) => GRID_CONTENT_MAX_WIDTH,
            (HostLayout::List, true) => CONTENT_WIDE_MAX_WIDTH,
            (HostLayout::List, false) => CONTENT_MAX_WIDTH,
        }
    }

    /// The space remaining for the records after the single unified left sidebar and page margins (R2).
    fn home_records_width(&self) -> Pixels {
        let metrics = self.metrics();
        let left_width = self.workbench_left_inline_width();
        (self.viewport_width - left_width).min(metrics.scale(self.content_max_width()))
            - metrics.scale(spacing::WIDE * 2.0)
    }

    /// Keyboard, scrolling and rendering use the same number of columns.
    pub(crate) fn hosts_grid_columns(&self) -> Option<usize> {
        if self.host_layout != HostLayout::Grid {
            return None;
        }
        let metrics = self.metrics();
        let content = self.home_records_width();
        let fits = ((content + metrics.scale(HOST_GRID_GAP))
            / metrics.scale(HOST_CARD_MIN_WIDTH + HOST_GRID_GAP))
        .floor();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let columns = fits.max(1.0) as usize;
        Some(columns)
    }

    /// The keyboard counts the direct preview first. It wraps independently
    /// above the uniform list, so only saved records contribute to its index.
    pub(crate) fn hosts_scroll_index(&self, row_index: usize) -> usize {
        let direct = usize::from(self.home_direct_target().is_some());
        row_index.saturating_sub(direct) / self.hosts_grid_columns().unwrap_or(1)
    }

    /// How far Up and Down move the keyboard's cursor: one card line in the grid, one
    /// row in the list. With no cursor yet, the first press lands on the first record.
    pub(super) fn hosts_vertical_step(&self) -> isize {
        match self.hosts_grid_columns() {
            Some(columns) if self.active_hosts_cursor().is_some() => {
                isize::try_from(columns).unwrap_or(1)
            }
            _ => 1,
        }
    }

    /// Lays the hosts out as cards or as rows, and persists the choice.
    pub(crate) fn set_host_layout(&mut self, layout: HostLayout, cx: &mut Context<Self>) {
        if self.host_layout != layout {
            self.host_layout = layout;
            self.persist_preferences();
            cx.notify();
        }
    }

    /// Folds the unified left sidebar to its icons, or opens its words again, and persists the choice (R2).
    pub(super) fn toggle_home_sidebar(&mut self, cx: &mut Context<Self>) {
        self.toggle_workbench_left(cx);
    }

    /// Formats a secondary-modifier shortcut (`Cmd+<key>` on macOS, `Ctrl+<key>` elsewhere)
    /// using the active keymap's platform formatter.
    fn secondary_key_label(&self, key: &str) -> String {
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
        self.hosts_cursor = None;
        self.home_menu = None;
        self.hosts_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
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
            || self.home_direct_target().is_some()
        {
            return None;
        }
        list.rows().iter().find_map(|row| match row {
            HostListRow::Host(host) => self.book.host(host.id).map(|_| host.id),
            HostListRow::Connection(row) => self.book.connection(row.id).map(|_| row.id),
            HostListRow::Group(_) => None,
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
                    self.hosts_cursor = None;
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

    /// Closes the connection form a test opened from the list, as its own close does.
    #[cfg(test)]
    pub fn hide_connection_for_test(&mut self, cx: &mut Context<Self>) {
        self.hide_connection(cx);
    }

    /// Whether one of the home page's menus is open.
    #[cfg(test)]
    #[must_use]
    pub fn home_menu_open(&self) -> bool {
        self.home_menu.is_some()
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
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            // The navigation uses the same surface as the tab strip.
            .bg(theme::swatch(palette::CHROME));
        if matches!(state, SectionState::Loading | SectionState::Failed) {
            let strings = self.strings();
            let mut card = self.section_card(Destination::Hosts, state);
            if state == SectionState::Failed {
                card = card.child(self.text_button(
                    SharedString::from("hosts.retry"),
                    strings.hosts_retry,
                    Variant::Primary,
                    cx,
                    |view, cx| view.retry_data_reads(cx),
                ));
            }
            return page.flex_col().overflow_y_scroll().child(
                div()
                    .debug_selector(|| "home".to_owned())
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(metrics.scale(spacing::SNUG))
                    .p(metrics.scale(spacing::LOOSE))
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

    /// One continuous surface from the search field to the last row.
    fn home_card(&self, main: Stateful<Div>) -> Div {
        div()
            .debug_selector(|| "home.card".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(super::PAGE_FLOOR))
            .border_l_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .overflow_hidden()
            .child(main)
    }

    /// Contextual Home sidebar content (All, Favorites, Recent, Vault, Groups tree, and
    /// Local Shell launcher) hosted inside the unified left workbench sidebar (R2).
    pub(super) fn home_sidebar_body(
        &self,
        list: &HostList,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let folded = false;
        let section = self.hosts.section();

        let mut bar = div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_h_0()
            .gap(metrics.space(spacing::HALF))
            .p(metrics.space(spacing::TIGHT))
            .bg(theme::swatch(palette::CHROME));

        let ring = theme::swatch(palette::FOCUS_RING);
        let keyboard_ring = self.sidebar_keyboard_focus;
        let places = [
            (
                0usize,
                HomeSection::All,
                Icon::Server,
                strings.hosts_view_all,
                list.total(),
            ),
            (
                1usize,
                HomeSection::Favorites,
                Icon::Star,
                ux.home_favorites_section,
                self.book.favorite_hosts().len(),
            ),
            (
                2usize,
                HomeSection::Recent,
                Icon::Clock,
                strings.hosts_view_recent,
                self.book.recent_records().len(),
            ),
        ];
        for (slot, place, icon, label, count) in places {
            let chosen = section == place;
            let selector = place.debug_selector();
            let focus = self.sidebar_place_focus[slot].clone();
            let focus_click = focus.clone();
            let item = if folded {
                components::sidebar_icon_item(icon, chosen, metrics)
            } else {
                components::sidebar_item(icon, label, (!chosen).then_some(count), chosen, metrics)
            };
            bar = bar.child(
                item.id(selector)
                    .debug_selector(move || selector.to_owned())
                    .track_focus(&focus)
                    .border_1()
                    .border_color(theme::clear())
                    .when(keyboard_ring, |item| {
                        item.focus(move |style| style.border_color(ring))
                    })
                    .when(folded, |item| item.tooltip(components::tooltip(label)))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.sidebar_keyboard_focus = false;
                        window.focus(&focus_click);
                        this.show_home_section(place.clone(), cx);
                    })),
            );
        }

        // First-class Vault entry: shares the single SecurityPage state with Settings (R1).
        let security = copy::security_for(self.workspace.locale());
        let vault_chosen = section == HomeSection::Vault;
        let vault_locked = self.vault_locked();
        let vault_count = self.security_record_count();
        let vault_focus = self.sidebar_place_focus[3].clone();
        let vault_focus_click = vault_focus.clone();
        let vault_icon = if vault_locked { Icon::Lock } else { Icon::Key };
        let vault_item = if folded {
            components::sidebar_icon_item(vault_icon, vault_chosen, metrics)
        } else if vault_locked {
            components::sidebar_item_status(
                vault_icon,
                security.vault_nav_title,
                security.vault_locked_badge,
                vault_chosen,
                metrics,
            )
        } else {
            components::sidebar_item(
                vault_icon,
                security.vault_nav_title,
                Some(vault_count),
                vault_chosen,
                metrics,
            )
        };
        let vault_tip = if vault_locked {
            format!(
                "{} · {}",
                security.vault_nav_title, security.vault_locked_badge
            )
        } else {
            format!("{} ({vault_count})", security.vault_nav_title)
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
                .when(folded, |item| item.tooltip(components::tooltip(vault_tip)))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.sidebar_keyboard_focus = false;
                    window.focus(&vault_focus_click);
                    this.show_home_section(HomeSection::Vault, cx);
                })),
        );

        bar = bar.child(
            div()
                .flex_none()
                .w_full()
                .my(metrics.scale(spacing::HAIRLINE))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER_SUBTLE)),
        );

        if folded {
            // The groups are one folder on the rail: pressing it opens the words, where
            // the tree is, rather than squeezing a tree into the width of an icon.
            let chosen = matches!(section, HomeSection::Group(_));
            let groups_focus = self.sidebar_groups_focus.clone();
            let groups_focus_click = groups_focus.clone();
            bar = bar.child(
                components::sidebar_icon_item(Icon::Folder, chosen, metrics)
                    .id("home.sidebar.groups")
                    .debug_selector(|| "home.sidebar.groups".to_owned())
                    .track_focus(&groups_focus)
                    .border_1()
                    .border_color(theme::clear())
                    .when(keyboard_ring, |item| {
                        item.focus(move |style| style.border_color(ring))
                    })
                    .tooltip(components::tooltip(ux.hosts_groups_title))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.sidebar_keyboard_focus = false;
                        window.focus(&groups_focus_click);
                        this.set_workbench_left_mode(
                            crate::app::workbench::WorkbenchLeftMode::Expanded,
                            cx,
                        );
                    })),
            );
        } else {
            bar = bar.child(self.home_group_tree(&section, window, cx));
        }

        // The local terminal sits at the sidebar's foot: it is this computer, not a
        // place of the list (ADR-3).
        let local_open = self.shell_menu_open && self.shell_menu_home;
        let anchor = self.home_local_anchor.clone();
        let local = if folded {
            components::sidebar_icon_item(Icon::Terminal, local_open, metrics)
        } else {
            components::sidebar_item(
                Icon::Terminal,
                ux.home_local_button,
                None,
                local_open,
                metrics,
            )
        };
        let local_focus = self.sidebar_place_focus[4].clone();
        let local_focus_click = local_focus.clone();
        bar.when(folded, |bar| bar.child(div().flex_1().min_h_0()))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .w_full()
                    .pt(metrics.scale(spacing::TIGHT))
                    .mt(metrics.scale(spacing::HALF))
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    .when(folded, |slot| slot.justify_center())
                    .child(
                        local
                            .id("home.local")
                            .debug_selector(|| "home.local".to_owned())
                            .track_focus(&local_focus)
                            .border_1()
                            .border_color(theme::clear())
                            .when(keyboard_ring, |item| {
                                item.focus(move |style| style.border_color(ring))
                            })
                            .when(!local_open, |item| {
                                item.tooltip(components::tooltip(if folded {
                                    ux.home_local_button
                                } else {
                                    ux.home_local_hint
                                }))
                            })
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.sidebar_keyboard_focus = false;
                                window.focus(&local_focus_click);
                                this.home_menu = None;
                                this.toggle_home_local_menu(cx);
                            })),
                    )
                    // Records where the entry is drawn, for the menu that opens beside it.
                    .child(
                        gpui::canvas(
                            move |bounds, _window, _cx| anchor.set(bounds),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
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
            .pl(metrics.scale(spacing::TIGHT))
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
                .gap(metrics.scale(spacing::HALF));
            if group_query_active {
                empty_box = empty_box.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(metrics.scale(spacing::HALF))
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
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
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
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
                    || self.group_search.read(cx).focus_handle().is_focused(window));
            let focused_path = self.focused_group_path.clone();
            let drawn = self.group_rows_drawn.clone();
            let row_height = metrics.control_height() + metrics.scale(spacing::HALF);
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
                            is_focused,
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
            .gap(metrics.scale(spacing::HALF))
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

    /// The group that currently holds virtual keyboard focus, for compatibility with tests.
    #[cfg(test)]
    pub fn group_focus_paths_for_test(&self) -> Vec<GroupPath> {
        self.focused_group_path.iter().cloned().collect()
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
    /// ↑↓ walk All, Favorites, Recent, Groups and Local terminal; Left/Right collapse and
    /// expand a group branch; F2 renames a group; Delete asks to delete a group; Enter/Space
    /// activates the focused entry; Tab goes back to the search and Escape to the list.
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
            Local,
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
                    } else {
                        window.focus(&self.sidebar_place_focus[4].clone());
                        cx.notify();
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
            (Some(4), _, _) => SidebarStop::Local,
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
            self.focus_hosts_search(window, cx);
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
        stops.push(SidebarStop::Local);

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
            (SidebarStop::Local, "enter" | "space") => {
                self.home_menu = None;
                self.toggle_home_local_menu(cx);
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
                        SidebarStop::Local => {
                            window.focus(&self.sidebar_place_focus[4].clone());
                            cx.notify();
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

    /// The right side of the page: the toolbar, what the page has to say, and the list.
    fn home_main(&self, list: &HostList, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let ux = copy::ux();
        let short = self.viewport_height < metrics.scale(SHORT_HEIGHT);

        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .when(!short, |body| body.min_h_0())
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::WIDE))
            .pt(metrics.scale(spacing::TIGHT))
            .pb(metrics.scale(spacing::SNUG))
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
                .gap(metrics.scale(spacing::TIGHT))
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
                            this.hosts_cursor = None;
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
                            this.hosts_cursor = None;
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
                        this.hosts_cursor = None;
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

        div()
            .id("home.scroll")
            .track_scroll(&self.home_scroll)
            .debug_selector(|| "home".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            // A short window scrolls the toolbar and the list as one column, so the list
            // keeps the height it needs instead of being squeezed under the toolbar.
            .when(short, |column| {
                column.min_h_0().overflow_y_scroll().overflow_x_hidden()
            })
            .when(!short, |column| column.min_h_0().overflow_hidden())
            // The hairline under the toolbar spans the page; the controls and the list
            // keep to one centred column.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_center()
                    .w_full()
                    .border_b_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    .child(
                        self.home_toolbar(window, cx)
                            .max_w(metrics.scale(self.content_max_width())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .when(!short, |column| column.min_h_0())
                    .child(body.w_full().max_w(metrics.scale(self.content_max_width()))),
            )
    }

    fn home_welcome_shown(&self) -> bool {
        self.book.hosts().is_empty()
            && self.book.connections().is_empty()
            && self.hosts.section() == HomeSection::All
            && !self.host_filters_active()
    }

    /// The selected place already names the filter. Keep a single, quiet
    /// heading in line with the data, and only label columns that are present.
    fn home_heading(&self, list: &HostList, rows: &[SnapshotRow]) -> Div {
        let metrics = self.metrics();
        let labels = copy::redesign_ux::redesign_ux_for(self.workspace.locale());
        let mut columns = MetaColumns::default();
        let mut open_count = 0;
        for row in rows {
            let (meta, open) = match row {
                SnapshotRow::Host(host) => (host.show_meta, host.open),
                SnapshotRow::Connection(conn) => (conn.show_meta, conn.open),
            };
            open_count += usize::from(open);
            if self.host_layout == HostLayout::List {
                columns = meta;
            }
        }
        let count = if list.matched_len() == list.total() {
            list.matched_len().to_string()
        } else {
            format!("{} / {}", list.matched_len(), list.total())
        };
        let title = if !self.home_sidebar_folded() && self.hosts.section() == HomeSection::All {
            labels.host_column.to_owned()
        } else {
            self.home_title()
        };
        let connected =
            copy::session_state_label(&SessionState::Connected, self.workspace.locale());
        let gap = metrics.space(spacing::SNUG);
        let mut heading = div()
            .flex()
            .flex_none()
            .items_center()
            .h(metrics.control_height())
            .border_1()
            .border_color(theme::clear())
            .px(gap)
            .gap(gap)
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .font_weight(metrics.medium_weight())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .truncate()
                            .min_w_0()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(|| "header.title".to_owned())
                            .child(components::line_text(title)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "header.count".to_owned())
                            .child(components::line_text(count)),
                    )
                    .when(open_count > 0, |row| {
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.scale(spacing::NARROW))
                                .min_w_0()
                                .overflow_hidden()
                                .text_color(theme::swatch(palette::POSITIVE))
                                .debug_selector(|| "header.live".to_owned())
                                .child(components::status_dot(Tone::Positive, metrics))
                                .child(div().min_w_0().truncate().child(components::line_text(
                                    format!("{open_count} {connected}"),
                                ))),
                        )
                    }),
            );
        if columns.tag || columns.time {
            // Mirror row_meta and row_facts_and_actions, including the invisible
            // space held by the action and the favourite star on resting rows.
            heading = heading
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(metrics.scale(spacing::TIGHT))
                        .when(columns.tag, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .w(metrics.scale(ROW_TAG_WIDTH))
                                    .min_w_0()
                                    .truncate()
                                    .debug_selector(|| "hosts.column.group".to_owned())
                                    .child(self.strings().host_field_group),
                            )
                        })
                        .when(columns.time, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .justify_end()
                                    .w(metrics.scale(ROW_TIME_WIDTH))
                                    .min_w_0()
                                    .truncate()
                                    .debug_selector(|| "hosts.column.time".to_owned())
                                    .child(labels.host_last_column),
                            )
                        })
                        .child(div().flex_none().w(metrics.small_icon_size()))
                        .child(div().flex_none().w(metrics.scale(ROW_ACTION_WIDTH))),
                )
                .child(div().flex_none().w(metrics.scale(STAR_TARGET_SIZE)))
                .child(div().flex_none().w(metrics.hit_target()));
        }
        heading
    }

    /// The toolbar of the list: the sidebar's switch, the search, the filter menu, the
    /// "⋯" menu and the one primary action, a new host (ADR-3).
    fn home_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        // The sidebar's fold is a tool of the page, so it leads the page's toolbar, as
        // in a file manager: the sidebar itself then starts with its places, and the
        // control is in one spot whether the sidebar is words or a rail.
        let folded = self.home_sidebar_folded();
        let toggle_tip = {
            let base = if folded {
                ux.home_sidebar_expand
            } else {
                ux.home_sidebar_collapse
            };
            match self.keymap.label("sidebar.toggle") {
                Some(shortcut) => SharedString::from(format!("{base} ({shortcut})")),
                None => SharedString::from(base),
            }
        };
        let toggle = components::icon_only_button(Icon::Sidebar, metrics)
            .id("home.sidebar.toggle")
            .debug_selector(|| "home.sidebar.toggle".to_owned())
            .tooltip(components::tooltip(toggle_tip))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.toggle_home_sidebar(cx);
            }));
        let focused = self.hosts_search.read(cx).focus_handle().is_focused(window);
        let empty = self.hosts.search().is_empty();
        let search = div()
            .flex_1()
            .min_w(metrics.scale(SEARCH_MIN_WIDTH))
            .debug_selector(|| "hosts.search".to_owned())
            .child(components::search_field(
                self.hosts_search.clone().into_any_element(),
                None,
                (empty && !focused).then(|| SharedString::from("/")),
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
        // One switch between the two layouts: it shows the layout a press would bring,
        // as a sidebar's fold button shows the side it would open.
        let (layout_icon, layout_next, layout_tip) = match self.host_layout {
            HostLayout::Grid => (Icon::Rows, HostLayout::List, ux.home_layout_list),
            HostLayout::List => (Icon::Grid, HostLayout::Grid, ux.home_layout_grid),
        };
        let layout = components::icon_only_button(layout_icon, metrics)
            .id("hosts.layout")
            .debug_selector(|| "hosts.layout".to_owned())
            .tooltip(components::tooltip(layout_tip))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.set_host_layout(layout_next, cx);
            }));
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

        components::toolbar_row(metrics)
            .px(metrics.scale(spacing::WIDE))
            .py(metrics.space(spacing::TIGHT))
            .debug_selector(|| "hosts.toolbar".to_owned())
            .flex_wrap()
            .child(toggle)
            .child(search)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .child(layout)
                    .child(filter)
                    .child(more)
                    .child({
                        let shortcut = self.secondary_key_label("n");
                        let new_tip = format!("{} ({shortcut})", strings.primary_hosts);
                        components::icon_label_button(
                            Icon::Plus,
                            strings.primary_hosts,
                            Variant::Primary,
                            metrics,
                        )
                        .h(metrics.control_height())
                        .id("hosts.new")
                        .debug_selector(|| "hosts.new".to_owned())
                        .tooltip(components::tooltip(SharedString::from(new_tip)))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.home_menu = None;
                                this.open_create_host(cx);
                            },
                        ))
                    }),
            )
    }

    /// The menu open over the home page, if one is: the filter, the "⋯" or a group's.
    pub(super) fn home_menu_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(choice) = &self.hosts.session_choice {
            if self.home_page_shown()
                && self.tab_list_focus.is_focused(window)
                && !self.tab_list_open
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
                anchor.bottom() + metrics.scale(spacing::HAIRLINE),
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
                        .gap(metrics.scale(spacing::HALF))
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .font_weight(metrics.medium_weight())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(label),
                        )
                        .child(control)
                };
                let mut protocols = components::segmented(metrics);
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
                                this.hosts_cursor = None;
                                cx.notify();
                            })),
                    );
                }
                let mut statuses = components::segmented(metrics);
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
                                this.hosts_cursor = None;
                                cx.notify();
                            })),
                    );
                }
                let mut card = components::menu_card("hosts.filter.menu", metrics)
                    .w(metrics.scale(FILTER_PANEL_WIDTH))
                    .max_w(viewport.width - metrics.scale(spacing::BASE * 2.0))
                    .gap(metrics.scale(spacing::SNUG))
                    .p(metrics.scale(spacing::SNUG))
                    .child(row(ux.hosts_protocol_label, protocols))
                    .child(row(ux.hosts_status_label, statuses));
                let saved_tags = all_host_tags(&self.book);
                if !saved_tags.is_empty() {
                    let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                    let active_tag = self.hosts.filter().tag().map(str::to_lowercase);
                    let mut tags_row = components::segmented(metrics)
                        .flex_wrap()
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
                                this.hosts_cursor = None;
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
                                    this.hosts_cursor = None;
                                    cx.notify();
                                })),
                        );
                    }
                    card = card.child(row(ops.host_tags_label, tags_row));
                }
                // The recent view is ordered by when, so it offers no other order.
                if self.hosts.section() != HomeSection::Recent {
                    let mut sorts = components::segmented(metrics);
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
                    .min(viewport.width - metrics.scale(spacing::BASE * 2.0));
                let position = gpui::point(
                    (anchor.right() - width).max(metrics.scale(spacing::BASE)),
                    anchor.bottom() + metrics.scale(spacing::HAIRLINE),
                );
                (card, position)
            }
            HomeMenu::More => {
                let mut card = components::menu_card("hosts.more.menu", metrics)
                    .w(metrics.scale(MENU_WIDTH))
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
                    let rename = path.clone();
                    let delete = path;
                    card = card
                        .child(components::menu_divider(metrics))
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
                let new_host_group = path.clone();
                let new_sub = path.clone();
                let rename = path.clone();
                let delete = path;
                let card = components::menu_card("hosts.group.menu", metrics)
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
                            .on_any_mouse_down(cx.listener(|this, _event, _window, cx| {
                                this.close_home_menu(cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(position)
                            .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                            .child(
                                div().occlude().child(components::menu_enter(
                                    card.id("home.menu.scroll")
                                        .max_h(
                                            (viewport.height - metrics.scale(spacing::LOOSE))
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
            .gap(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HALF))
            .px(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::ACCENT_TINT))
            .debug_selector(|| "hosts.selection".to_owned())
            .child(
                div()
                    .flex_none()
                    .px(metrics.scale(spacing::HALF))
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
            .child(
                components::compact_button(ux.hosts_group_move, Variant::Secondary, metrics)
                    .id("hosts.select.move")
                    .debug_selector(|| "hosts.select.move".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_group_dialog(GroupAction::Move, window, cx);
                    })),
            )
            .child({
                let btn = components::compact_button(
                    ux.hosts_batch_open,
                    if has_ssh_selected {
                        Variant::Secondary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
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
        let label = target.label();
        let effective_port = target.port.unwrap_or(shellune_core::DEFAULT_SSH_PORT);
        let parsed_fields = format!(
            "{}: {} · {}: {} · {}: {} — {}",
            ops.quick_ssh_field_host,
            target.host,
            ops.quick_ssh_field_port,
            effective_port,
            ops.quick_ssh_field_user,
            target.user,
            ops.quick_ssh_preview_hint,
        );
        components::list_row_frame(
            if enter {
                ControlState::Selected
            } else {
                ControlState::Resting
            },
            metrics,
        )
        .flex_none()
        .id("hosts.direct")
        .debug_selector(|| "hosts.direct".to_owned())
        .cursor_pointer()
        .tooltip(components::tooltip(label.clone()))
        .on_click(cx.listener(move |this, _, window, cx| {
            // The rendered choice, not a different address typed after the click began.
            if this.home_direct_target().as_ref() == Some(&target) {
                this.connect_quick_target(&target, window, cx);
            }
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.body_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "hosts.direct.target".to_owned())
                        .child(components::line_text(format!("SSH · {label}"))),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "hosts.direct.parsed".to_owned())
                        .child(SharedString::from(parsed_fields)),
                ),
        )
        .when(enter, |row| {
            row.child(components::kbd(ux.home_quick_enter, metrics))
        })
        .child(
            components::compact_button(ops.quick_ssh_confirm, Variant::Primary, metrics)
                .id(action)
                .debug_selector(move || action.to_owned()),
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
            .gap(metrics.scale(spacing::HAIRLINE))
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
        let body = body.when(!self.home_welcome_shown(), |body| {
            body.child(self.home_heading(list, &rows))
        });
        if rows.is_empty() {
            return body.child(self.hosts_empty_list(cx));
        }
        if let Some(columns) = self.hosts_grid_columns() {
            // The cards are their own surfaces, so the grid lies on the page itself:
            // as tall as its lines, and scrolling inside the room there is when taller.
            let lines = rows.len().div_ceil(columns);
            #[allow(clippy::cast_precision_loss)]
            let content = self.hosts_grid_line_height() * lines as f32;
            let grid = div()
                .relative()
                .flex()
                .flex_col()
                .flex_shrink()
                .w_full()
                .min_w_0()
                .when(!short, |grid| grid.min_h_0())
                .h(content)
                .overflow_hidden()
                .debug_selector(|| "hosts.panel".to_owned())
                .child(self.hosts_virtual_list(rows, Some(columns), cx))
                .child(crate::app::scrollbar::for_list(
                    "hosts.rows.scrollbar",
                    &self.hosts_scroll,
                ));
            return body.child(grid).children(self.home_more_ways(list, cx));
        }
        // Hairlines keep the virtualised rows in the page, without a nested card.
        #[allow(clippy::cast_precision_loss)]
        let content = metrics.list_row_height() * rows.len() as f32 + px(PANEL_EDGES);
        let panel = div()
            .relative()
            .flex()
            .flex_col()
            .flex_shrink()
            .w_full()
            .min_w_0()
            .when(!short, |panel| panel.min_h_0())
            .h(content)
            .border_t_1()
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .overflow_hidden()
            .debug_selector(|| "hosts.panel".to_owned())
            .child(self.hosts_virtual_list(rows, None, cx))
            // The bar comes after the list, so it reads the offsets the list wrote
            // this frame; it draws over the list's right edge and takes no room.
            .child(crate::app::scrollbar::for_list(
                "hosts.rows.scrollbar",
                &self.hosts_scroll,
            ));
        body.child(panel).children(self.home_more_ways(list, cx))
    }

    /// Whether a small book offers its other starting points under the list: the
    /// whole list, nothing typed, narrowed or picked, and fewer records than
    /// [`MORE_WAYS_BELOW`].
    fn home_more_ways_applies(&self, list: &HostList) -> bool {
        self.hosts.section() == HomeSection::All
            && self.hosts.search().trim().is_empty()
            && self.hosts.filter().status() == HostStatusFilter::Any
            && self.hosts.filter().protocol() == HostProtocolFilter::All
            && self.hosts.filter().tag().is_none()
            && self.hosts.selected().is_empty()
            && list.total() > 0
            && list.total() < MORE_WAYS_BELOW
            && self.home_book_fits_with_room(list)
    }

    /// Whether every record of the book is in view with a line to spare under it.
    ///
    /// The other ways to start are an offer for a page that is mostly room; in a short
    /// or narrow window they would take the room the records need and cut the last
    /// line of cards off, so they step aside there.
    fn home_book_fits_with_room(&self, list: &HostList) -> bool {
        let metrics = self.metrics();
        #[allow(clippy::cast_precision_loss)]
        let records = match self.hosts_grid_columns() {
            Some(columns) => {
                let lines = list.total().div_ceil(columns.max(1));
                self.hosts_grid_line_height() * lines as f32
            }
            None => metrics.list_row_height() * list.total() as f32,
        };
        records + metrics.scale(HOME_FRAME_HEIGHT) <= self.viewport_height
    }

    /// The starting points of a small book: the search's quick connect, an SSH
    /// configuration import, an import from other clients, a WebDAV pull, the local
    /// terminal and a restore, each a pill with what it does in its tooltip (R4).
    fn home_more_ways(&self, list: &HostList, cx: &mut Context<Self>) -> Option<Div> {
        if !self.home_more_ways_applies(list) {
            return None;
        }
        let metrics = self.metrics();
        let ux = copy::ux();
        let backup = copy::backup_for(self.workspace.locale());
        let words = copy::import_for(self.workspace.locale());
        let tile = |key: &'static str, icon: Icon, title: &'static str, hint: &'static str| {
            start_chip(format!("home.more.{key}"), icon, title, hint, metrics)
        };
        // One quiet line of pills, not a second grid of cards: a book with hosts in it
        // is about those hosts, and the other ways in only need to be one press away.
        let tiles = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                tile(
                    "quick",
                    Icon::ArrowRight,
                    ux.home_more_quick,
                    ux.home_more_quick_hint,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.focus_hosts_search(window, cx);
                })),
            )
            .child(
                tile(
                    "import",
                    Icon::Import,
                    ux.home_import,
                    ux.home_more_import_hint,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_import(cx);
                })),
            )
            .child(
                tile(
                    "clients",
                    Icon::Import,
                    words.home_clients,
                    words.home_clients_hint,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_client_import(cx);
                })),
            )
            .child(
                tile(
                    "pull",
                    Icon::Download,
                    words.home_pull,
                    words.home_pull_hint,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.pull_from_home(window, cx);
                })),
            )
            .child(
                tile(
                    "local",
                    Icon::Terminal,
                    ux.home_local_button,
                    ux.home_local_hint,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    let choice = this.workspace.shell_choice();
                    this.launch_choice(choice, window, cx);
                })),
            )
            .child(
                tile(
                    "restore",
                    Icon::FolderOpen,
                    backup.home_restore,
                    ux.home_more_restore_hint,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.choose_backup_import(cx);
                })),
            );
        Some(
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .w_full()
                .gap(metrics.scale(spacing::SNUG))
                .mt(metrics.scale(spacing::SNUG))
                .pt(metrics.scale(spacing::BASE))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER_SUBTLE))
                .debug_selector(|| "home.more".to_owned())
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(components::line_text(ux.home_more_ways)),
                )
                .child(tiles),
        )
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
                    .gap(metrics.scale(spacing::TIGHT))
                    .px(metrics.scale(spacing::SNUG))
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
            Variant::Secondary,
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
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        components::icon_label_button(
                            Icon::Plus,
                            strings.primary_hosts,
                            Variant::Primary,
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

    /// The welcome of a book with no record: what a host is, the one main way to get
    /// one, and the six other ways to start - quick connect, an SSH configuration, other
    /// clients, a WebDAV pull, the local terminal and a backup - as the tiles a small
    /// book shows (as pills) under its list (R4). They wrap two a line, so a narrow
    /// window stacks them rather than cutting one off.
    ///
    /// It stands in the middle of the room the list would take, not at its top: a
    /// first start is a page of its own, and a row of buttons under the toolbar with an
    /// empty window below read as a page that had not finished loading.
    fn home_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let backup = copy::backup_for(self.workspace.locale());
        let import_words = copy::import_for(self.workspace.locale());
        let shortcut = self.secondary_key_label("n");

        let emblem = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.scale(WELCOME_EMBLEM_SIZE))
            .rounded(px(radius::XLARGE))
            .bg(theme::swatch(palette::ACCENT_TINT))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.28))
            .elevation(theme::Elevation::Raised)
            .child(icons::icon(
                Icon::Server,
                metrics.scale(WELCOME_EMBLEM_ICON_SIZE),
                theme::swatch(palette::ACCENT),
            ));
        let words = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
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
        .px(metrics.scale(spacing::WIDE))
        // The shortcut rides on the button in the button's own ink, a veil of it
        // behind: a keycap from the page's palette was a dark block on the accent.
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(metrics.scale(components::KBD_HEIGHT))
                .px(metrics.scale(spacing::NARROW))
                .rounded(px(radius::SMALL))
                .bg(theme::faded(theme::swatch(palette::ON_ACCENT), 0.14))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::ON_ACCENT))
                .child(shortcut),
        )
        .id("hosts.empty.new")
        .debug_selector(|| "hosts.empty.new".to_owned())
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.open_create_host(cx);
        }));

        let tiles = div()
            .flex()
            .flex_wrap()
            .w_full()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                start_tile(
                    "hosts.empty.quick".to_owned(),
                    Icon::ArrowRight,
                    ux.home_more_quick,
                    ux.home_more_quick_hint,
                    metrics,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.focus_hosts_search(window, cx);
                })),
            )
            .child(
                start_tile(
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
                start_tile(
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
                start_tile(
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
                start_tile(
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
                start_tile(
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
        let others = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(metrics.scale(WELCOME_TILES_MAX_WIDTH))
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(components::line_text(ux.home_more_ways)),
            )
            .child(tiles);

        let welcome = div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::LOOSE))
            .px(metrics.scale(spacing::LOOSE))
            .py(metrics.scale(spacing::SPACIOUS))
            .debug_selector(|| "hosts.empty".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(metrics.scale(spacing::BASE))
                    .child(emblem)
                    .child(words)
                    .child(new_host),
            )
            .child(others);
        theme::enter(welcome, "hosts.empty.enter", theme::Enter::Rise)
    }

    /// The list itself: a uniform list that is asked for the rows it shows.
    ///
    /// The closure cannot borrow the view, so it is handed the prepared rows and a weak
    /// handle for the actions a row offers. What it never gets is the book: five
    /// thousand hosts are five thousand rows of data, and building an element for one of
    /// them only happens when that row is about to be drawn.
    #[allow(clippy::needless_pass_by_value)]
    /// The height of one line of the card grid: a card and the gap under it.
    fn hosts_grid_line_height(&self) -> Pixels {
        let metrics = self.metrics();
        metrics.scale(HOST_CARD_HEIGHT + HOST_GRID_GAP)
    }

    fn hosts_virtual_list(
        &self,
        rows: Rc<Vec<SnapshotRow>>,
        grid: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let weak = cx.entity().downgrade();
        let row_height = metrics.list_row_height();
        let card_height = metrics.scale(HOST_CARD_HEIGHT);
        let line_height = self.hosts_grid_line_height();
        let gap = metrics.scale(HOST_GRID_GAP);
        // How many rows one frame is asked to build is recorded, not asserted: the list
        // is the thing that decides which rows are visible, and this is what it decided.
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
            row_height * 2.0
        } else {
            px(0.0)
        };
        let search_query = SharedString::from(self.hosts.search().trim().to_owned());
        let card = grid.is_some();
        let record = move |row: &SnapshotRow, height: Pixels| -> AnyElement {
            match row {
                SnapshotRow::Host(host) => host_row_element(
                    host,
                    &weak,
                    height,
                    prefix,
                    search_query.as_ref(),
                    card,
                    metrics,
                    strings,
                    ux,
                )
                .into_any_element(),
                SnapshotRow::Connection(connection) => connection_row_element(
                    connection,
                    &weak,
                    height,
                    search_query.as_ref(),
                    card,
                    metrics,
                    strings,
                    ux,
                )
                .into_any_element(),
            }
        };
        let count = grid.map_or(rows.len(), |columns| rows.len().div_ceil(columns));
        uniform_list("hosts.rows", count, move |range, _window, _cx| {
            drawn.set(drawn.get().max(range.len()));
            let Some(columns) = grid else {
                return rows[range]
                    .iter()
                    .map(|row| record(row, row_height))
                    .collect::<Vec<_>>();
            };
            range
                .map(|line| {
                    // Every line is one height, as the virtual list requires: the
                    // card's and the gap under it.
                    let frame = div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .h(line_height)
                        .pb(gap)
                        .gap(gap);
                    let cards = grid_line(line, rows.len(), columns);
                    let empty = columns - cards.len();
                    frame
                        .children(rows[cards].iter().map(|row| record(row, card_height)))
                        // A short last line keeps the width of a full one, so
                        // its cards stand in the columns above them. A spacer
                        // takes a card's padding and edge as well: a flex basis
                        // of zero still counts them, and a bare spacer would
                        // leave the last cards wider than the ones above.
                        .children((0..empty).map(|_| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .p(metrics.scale(spacing::SNUG))
                                .border_1()
                                .border_color(gpui::transparent_black())
                        }))
                        .into_any_element()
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

    /// The chip, and its tooltip, of a saved connection that keeps no way to sign in (R4).
    fn credential_missing_chip(&self) -> (SharedString, SharedString) {
        let words = copy::import_for(self.workspace.locale());
        (
            SharedString::from(words.credential_missing),
            SharedString::from(words.host_credential_missing_tip),
        )
    }

    /// Reads every row of the list once, for the frame about to be drawn.
    fn host_rows_snapshot(&self, list: &HostList) -> Rc<Vec<SnapshotRow>> {
        let metrics = self.metrics();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let cursor = self.active_hosts_cursor();
        let enter = self.home_enter_target(list);
        // Break on the space the list actually has after navigation. A manually
        // expanded sidebar can take most of a narrow window.
        let show_meta = self.host_layout == HostLayout::Grid
            || self.home_records_width() >= metrics.scale(ROW_META_MIN_WIDTH);
        let mut rows = Vec::with_capacity(list.len());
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
                HostListRow::Group(_) => {}
                HostListRow::Host(host) => {
                    let Some(saved) = self.book.host(host.id) else {
                        continue;
                    };
                    let recent = self.book.recent_of(host.id);
                    rows.push(SnapshotRow::Host(HostRowView {
                        id: host.id,
                        number: hosts,
                        name: SharedString::from(saved.name().to_owned()),
                        monogram: monogram(host.id, saved.name()),
                        platform: self
                            .host_platform(host.id)
                            .map(|id| SharedString::from(id.to_owned())),
                        target: SharedString::from(self.saved_ssh_target(saved)),
                        group: show_meta
                            .then(|| saved.group_text().map(SharedString::from))
                            .flatten(),
                        tags: saved
                            .tags()
                            .iter()
                            .map(|tag| SharedString::from(tag.clone()))
                            .collect(),
                        open: self.host_is_open(host.id),
                        last: recent.as_ref().filter(|_| show_meta).map(|recent| {
                            SharedString::from(copy::relative_time(
                                recent.last_connected_unix(),
                                now,
                                copy::Locale::current(),
                            ))
                        }),
                        last_exact: recent.as_ref().map(|recent| {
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
                        enter: enter == Some(host.id),
                        show_meta: MetaColumns::default(),
                        selecting: !self.hosts.selected().is_empty(),
                        favorite: self.book.is_favorite(host.id),
                        key_missing: saved
                            .identity_file()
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
                        vault_missing: saved
                            .managed_key_id()
                            .filter(|id| self.security_vault_key_missing(*id))
                            .map(|_| {
                                let security = copy::security_for(self.workspace.locale());
                                (
                                    SharedString::from(security.vault_key_missing_chip),
                                    SharedString::from(security.vault_key_missing_tip),
                                )
                            })
                            .or_else(|| {
                                saved
                                    .credential_id()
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
                        credential_missing: crate::app::hosts::host_credential_missing(saved)
                            .then(|| self.credential_missing_chip()),
                    }));
                    hosts += 1;
                }
                HostListRow::Connection(row) => {
                    let Some(saved) = self.book.connection(row.id) else {
                        continue;
                    };
                    let recent = self.book.recent_of(row.id);
                    rows.push(SnapshotRow::Connection(ConnectionRowView {
                        id: row.id,
                        number: connections,
                        name: SharedString::from(saved.name().to_owned()),
                        monogram: monogram(row.id, saved.name()),
                        protocol: SharedString::from(saved.protocol().label()),
                        target: SharedString::from(self.record_target(&saved)),
                        group: show_meta
                            .then(|| saved.group_text().map(SharedString::from))
                            .flatten(),
                        open: self.record_is_open(row.id),
                        last: recent.as_ref().filter(|_| show_meta).map(|recent| {
                            SharedString::from(copy::relative_time(
                                recent.last_connected_unix(),
                                now,
                                copy::Locale::current(),
                            ))
                        }),
                        last_exact: recent.as_ref().map(|recent| {
                            SharedString::from(format!(
                                "{} {} · {} {}",
                                self.strings().host_last_connected,
                                format_unix(recent.last_connected_unix()),
                                recent.connections(),
                                self.strings().host_connection_count
                            ))
                        }),
                        cursor: cursor == Some(row.id),
                        enter: enter == Some(row.id),
                        favorite: self.book.is_favorite(row.id),
                        show_meta: MetaColumns::default(),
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
                        credential_missing: crate::app::hosts::record_credential_missing(&saved)
                            .then(|| self.credential_missing_chip()),
                    }));
                    connections += 1;
                }
            }
        }
        // The columns are decided for the whole list, not per row, so every row that
        // draws one draws it at the same x.
        // A group column says something only when the rows differ in it: a list
        // narrowed to one group (the sidebar's choice) would repeat that choice on
        // every row and squeeze the names for it.
        let mut groups = rows.iter().map(|row| match row {
            SnapshotRow::Host(host) => host.group.as_ref(),
            SnapshotRow::Connection(connection) => connection.group.as_ref(),
        });
        let first = groups.next().flatten();
        let groups_differ = first.is_some_and(|first| groups.any(|group| group != Some(first)))
            || (first.is_none() && groups.any(|group| group.is_some()));
        let search_trimmed = self.hosts.search().trim();
        let in_single_group = matches!(self.hosts.section(), HomeSection::Group(_));
        let search_shows_tag = !search_trimmed.is_empty()
            && rows.iter().any(|row| {
                let group = match row {
                    SnapshotRow::Host(host) => host.group.as_deref(),
                    SnapshotRow::Connection(connection) => connection.group.as_deref(),
                };
                group.is_some_and(|text| {
                    !in_single_group
                        || !crate::app::palette::highlights(text, search_trimmed).is_empty()
                })
            });
        let columns = MetaColumns {
            tag: groups_differ || search_shows_tag,
            time: rows.iter().any(|row| match row {
                SnapshotRow::Host(host) => host.last.is_some(),
                SnapshotRow::Connection(connection) => connection.last.is_some(),
            }),
        };
        for row in &mut rows {
            match row {
                SnapshotRow::Host(host) => host.show_meta = columns,
                SnapshotRow::Connection(connection) => connection.show_meta = columns,
            }
        }
        Rc::new(rows)
    }

    #[cfg(test)]
    pub fn home_tag_column_shown_for_test(&self) -> bool {
        let list = self
            .hosts
            .list(&self.book, &self.groups, &|id| self.record_is_open(id));
        self.host_rows_snapshot(&list).iter().any(|row| match row {
            SnapshotRow::Host(host) => host.show_meta.tag && host.group.is_some(),
            SnapshotRow::Connection(connection) => {
                connection.show_meta.tag && connection.group.is_some()
            }
        })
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
                .gap(metrics.scale(spacing::TIGHT))
                .h(row_height)
                .px(metrics.scale(spacing::TIGHT))
                .rounded(px(radius::SMALL))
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
            .p(metrics.scale(spacing::HAIRLINE))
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
            .rounded(px(radius::MEDIUM))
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
        let (header, subtitle) = self.modal_header(
            Some(Icon::Folder),
            title,
            None,
            "hosts.group.close",
            cx,
            |this, cx| {
                this.close_group_dialog(cx);
            },
        );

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
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::LOOSE))
            .pb(metrics.scale(spacing::LOOSE))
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
            Variant::Danger
        } else {
            Variant::Primary
        };
        let footer = components::modal_footer(metrics)
            .child(
                components::compact_button(strings.host_cancel, Variant::Ghost, metrics)
                    .h(metrics.control_height())
                    .id("hosts.group.cancel")
                    .debug_selector(|| "hosts.group.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_group_dialog(cx);
                    })),
            )
            .child(
                components::compact_button(confirm, confirm_variant, metrics)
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
/// Carries no per-row `FocusHandle`: focus lives on the single container `group_list_focus`
/// and is drawn via `is_focused`, keeping focus handles `O(1)` at any tree size.
/// What every row of the sidebar's group list shares.
#[derive(Clone, Copy)]
struct GroupRowLayout {
    height: Pixels,
    /// Whether a leaf keeps the chevron's column because some row has one.
    reserve_chevron: bool,
}

#[allow(clippy::too_many_arguments)]
fn group_tree_row_element(
    group: &SidebarGroupRow,
    number: usize,
    section: &HomeSection,
    is_focused: bool,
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
    let ring = theme::swatch(palette::FOCUS_RING);
    let more = components::icon_only_button(Icon::More, metrics)
        .size(metrics.scale(CHEVRON_SIZE))
        .invisible()
        .group_hover(GROUP_ROW, |style| style.visible())
        .id(SharedString::from(format!("hosts.tree.{number}.more")))
        .debug_selector(move || format!("hosts.tree.{number}.more"))
        .tooltip(components::tooltip(copy::ux().home_card_more))
        .on_click(move |event: &gpui::ClickEvent, _window, cx| {
            cx.stop_propagation();
            let _ = more_weak.update(cx, |this, cx| {
                this.dismiss_open_launcher();
                this.host_menu = None;
                this.home_menu = Some(HomeMenu::Group(more_path.clone(), event.position()));
                cx.notify();
            });
        });
    let toggle = if group.has_children {
        components::icon_only_button(chevron, metrics)
            .size(metrics.scale(CHEVRON_SIZE))
            .id(SharedString::from(format!("hosts.tree.{number}.toggle")))
            .debug_selector(move || format!("hosts.tree.{number}.toggle"))
            .on_click(move |_event, _window, cx| {
                cx.stop_propagation();
                let _ = toggle_weak.update(cx, |this, cx| {
                    this.toggle_group_row(Some(toggle_path.clone()), cx);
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
                .size(metrics.scale(CHEVRON_SIZE))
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
    let item = if group_marks.is_empty() {
        components::sidebar_item_in(
            Icon::Folder,
            label,
            Some(group.hosts),
            chosen,
            Some(GROUP_ROW),
            metrics,
        )
    } else {
        sidebar_group_item_highlighted(
            Icon::Folder,
            label,
            group_marks,
            Some(group.hosts),
            chosen,
            Some(GROUP_ROW),
            metrics,
        )
    };
    div()
        .id(SharedString::from(format!("hosts.tree.{number}")))
        .debug_selector(move || format!("hosts.tree.{number}"))
        .group(GROUP_ROW)
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::HALF))
        .h(row_height)
        .w_full()
        .min_w_0()
        .relative()
        .pl(metrics.scale(GROUP_INDENT * group.depth as f32))
        .border_1()
        .border_color(if is_focused { ring } else { theme::clear() })
        .rounded(px(radius::MEDIUM))
        .children(toggle)
        .child(item.flex_1())
        // The action takes the count's place while the row is pointed at, so the
        // counts share the edge the entries above them use.
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(metrics.scale(spacing::HALF))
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
            move |event: &gpui::MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                let _ = menu_weak.update(cx, |this, cx| {
                    this.dismiss_open_launcher();
                    this.host_menu = None;
                    this.home_menu = Some(HomeMenu::Group(menu_path.clone(), event.position));
                    cx.notify();
                });
            },
        )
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

fn highlighted_tag(
    label: SharedString,
    marks: Vec<std::ops::Range<usize>>,
    metrics: Metrics,
) -> Div {
    #[cfg(test)]
    home_highlights::record_tag(label.as_ref(), &marks);
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics.scale(TAG_HEIGHT))
        .px(metrics.scale(spacing::TIGHT))
        .rounded_full()
        .bg(theme::swatch(palette::SURFACE_SELECTED))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .min_w_0()
        .child(
            div()
                .min_w_0()
                .truncate()
                .child(components::highlighted_text(label, marks)),
        )
}

fn sidebar_group_item_highlighted(
    icon: Icon,
    label: String,
    marks: Vec<std::ops::Range<usize>>,
    count: Option<usize>,
    selected: bool,
    yields_to: Option<&'static str>,
    metrics: Metrics,
) -> Div {
    #[cfg(test)]
    home_highlights::record(&label, &marks);
    let (fill, ink, icon_ink, count_ink) = if selected {
        (
            Some(palette::ACCENT_TINT),
            palette::ACCENT_ON_TINT,
            palette::ACCENT,
            palette::ACCENT_ON_TINT,
        )
    } else {
        (
            None,
            palette::TEXT_SECONDARY,
            palette::TEXT_MUTED,
            palette::TEXT_MUTED,
        )
    };
    let hover_fill = theme::swatch(palette::SURFACE_HOVER);
    let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
    let ink_color = theme::swatch(ink);
    let icon_color = theme::swatch(icon_ink);
    div()
        .group(components::ICON_GROUP)
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .h(metrics.control_height())
        .px(metrics.scale(spacing::TIGHT))
        .rounded(px(radius::MEDIUM))
        .when_some(fill, |item, fill| item.bg(theme::swatch(fill)))
        .text_size(metrics.label_size())
        .text_color(ink_color)
        .when(selected, |item| item.font_weight(metrics.medium_weight()))
        .cursor_pointer()
        .when(!selected, |item| {
            item.hover(move |style| style.bg(hover_fill).text_color(hover_ink))
        })
        .child(
            icons::icon(icon, metrics.icon_size(), icon_color).when(!selected, |icon| {
                icon.group_hover(components::ICON_GROUP, move |style| {
                    style.text_color(hover_ink)
                })
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(components::highlighted_text(label, marks)),
        )
        .children(count.map(|count| {
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(count_ink))
                .when_some(yields_to, |count, group| {
                    count.group_hover(group, |style| style.invisible())
                })
                .child(SharedString::from(count.to_string()))
        }))
}

/// The two lines of a row: the name with what is said beside it, and the address, each
/// ending in an ellipsis where the row is too narrow.
fn row_text(
    title: SharedString,
    subtitle: SharedString,
    monospace: bool,
    beside_title: Option<AnyElement>,
    query: &str,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(metrics.scale(ROW_TEXT_MIN_WIDTH))
        .gap(metrics.scale(spacing::HALF))
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::NARROW))
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.body_size())
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(home_highlighted_line(title, query)),
                )
                .children(beside_title),
        )
        .child(
            div().flex().min_w_0().child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(monospace, |line| {
                        line.font_family(crate::app::terminal::monospace_family())
                    })
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(home_highlighted_line(subtitle, query)),
            ),
        )
}

/// The quiet facts at a row's right end: the group tag, when it was last reached and
/// the state dot.
///
/// They stand in columns of their own: the tag column is left-aligned and the time
/// column right-aligned, both of a fixed width, and a row without a tag or a time leaves
/// its column empty rather than letting the rest slide left (ADR-3). In a window too
/// narrow for them both columns are left out of every row alike.
///
/// The dot is drawn only while this window holds a running session to the record: a
/// record that was only saved has no state to show, and an "offline" it never had would
/// be a guess (R2). Its place is kept either way, so the columns line up.
#[allow(clippy::too_many_arguments)]
fn row_meta(
    number: usize,
    prefix: &'static str,
    show_meta: MetaColumns,
    group: Option<SharedString>,
    last: Option<(SharedString, SharedString)>,
    open: bool,
    query: &str,
    metrics: Metrics,
    ux: &'static UxStrings,
) -> Div {
    let dot = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.small_icon_size());
    let tag_column = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_start()
        .w(metrics.scale(ROW_TAG_WIDTH))
        .min_w_0()
        .children(group.map(|group| {
            let marks = if query.is_empty() {
                Vec::new()
            } else {
                crate::app::palette::highlights(group.as_ref(), query)
            };
            #[cfg(test)]
            if !marks.is_empty() {
                home_highlights::record_tag(group.as_ref(), &marks);
            }
            div()
                .id(SharedString::from(format!("{prefix}.tag.{number}")))
                .debug_selector(move || format!("{prefix}.tag.{number}"))
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .tooltip(components::tooltip(group.clone()))
                .child(components::highlighted_text(group, marks))
        }));
    let time_column = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .w(metrics.scale(ROW_TIME_WIDTH))
        .min_w_0()
        .children(last.map(|(last, exact)| {
            div()
                .id(SharedString::from(format!("{prefix}.last.{number}")))
                .debug_selector(move || format!("{prefix}.last.{number}"))
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .tooltip(components::tooltip(exact))
                .child(components::line_text(last))
        }));
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT))
        .when(show_meta.tag, |meta| meta.child(tag_column))
        .when(show_meta.time, |meta| meta.child(time_column))
        .child(if open {
            dot.id(SharedString::from(format!("{prefix}.state.{number}")))
                .debug_selector(move || format!("{prefix}.state.{number}"))
                .tooltip(components::tooltip(ux.hosts_status_connected))
                .child(components::status_dot(Tone::Positive, metrics))
                .into_any_element()
        } else {
            dot.into_any_element()
        })
}

/// One starting point: an icon tile, a name and one line on what it does, the whole
/// card a target. The welcome and the foot of a small book both draw these, so a way
/// to start looks the same wherever it is offered.
fn start_tile(
    selector: String,
    icon: Icon,
    title: &'static str,
    hint: &'static str,
    metrics: Metrics,
) -> Stateful<Div> {
    let arrow_ink = theme::swatch(palette::ACCENT);
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .group(START_TILE_GROUP)
        .flex()
        .flex_1()
        // Two a row: four tiles laid three and one stretched the last across the page.
        .flex_basis(gpui::relative(0.4))
        .items_center()
        .gap(metrics.scale(spacing::SNUG))
        .min_w(metrics.scale(MORE_TILE_MIN_WIDTH))
        .p(metrics.scale(spacing::SNUG))
        .rounded(px(radius::LARGE))
        .bg(theme::swatch(palette::RAISED))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::RAISED))
                .border_color(theme::swatch(palette::BORDER_STRONG))
        })
        .child(components::leading_icon(icon, Tone::Accent, metrics))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .child(
                    div()
                        .truncate()
                        .text_size(metrics.label_size())
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(components::line_text(title)),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(components::line_text(hint)),
                ),
        )
        // A quiet arrow that comes forward under the pointer: the card goes somewhere.
        .child(
            icons::icon(
                Icon::ChevronRight,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_PLACEHOLDER),
            )
            .flex_none()
            .group_hover(START_TILE_GROUP, move |style| style.text_color(arrow_ink)),
        )
}

/// A compact way to start: an icon and a name on a pill, with what it does in its
/// tooltip. It is the quiet sibling of [`start_tile`], for a page that already has a
/// list to show.
fn start_chip(
    selector: String,
    icon: Icon,
    title: &'static str,
    hint: &'static str,
    metrics: Metrics,
) -> Stateful<Div> {
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::NARROW))
        .h(metrics.compact_control_height())
        .px(metrics.scale(spacing::SNUG))
        .rounded_full()
        .bg(theme::swatch(palette::CARD))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .elevation(theme::Elevation::Raised)
        .text_size(metrics.label_size())
        .font_weight(metrics.medium_weight())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::CARD))
                .border_color(theme::swatch(palette::BORDER_STRONG))
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
        })
        .tooltip(components::tooltip(hint))
        .child(
            icons::icon(
                icon,
                metrics.small_icon_size(),
                theme::swatch(palette::ACCENT),
            )
            .flex_none(),
        )
        .child(components::line_text(title))
}

/// The hover group of one [`start_tile`].
const START_TILE_GROUP: &str = "start-tile";

/// Reserve one action column for every row, including resting rows. The
/// Enter hint occupies the name column so it cannot move group and time.
fn row_facts_and_actions(meta: Div, connect: Stateful<Div>, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT))
        .child(meta)
        .child(
            div()
                .flex()
                .justify_end()
                .w(metrics.scale(ROW_ACTION_WIDTH))
                .child(connect),
        )
}

#[allow(clippy::too_many_arguments)]
fn record_action(
    id: HostId,
    selector: String,
    open: bool,
    emphasized: bool,
    card: bool,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
    strings: &'static Strings,
) -> Stateful<Div> {
    let labels = copy::redesign_ux::redesign_ux_for(copy::Locale::current());
    let (label, tip) = if open {
        (labels.host_switch, labels.host_switch)
    } else {
        (strings.remote_connect, copy::ux().hosts_connect_hint)
    };
    let view = weak.clone();
    components::row_action_button(label, card || open || emphasized, metrics)
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .when(card, |btn| {
            btn.h(metrics.scale(CARD_TOOL_SIZE))
                .px(metrics.scale(spacing::TIGHT))
        })
        .tooltip(components::tooltip(tip))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = view.update(cx, |view, cx| view.open_home_record(id, window, cx));
        })
}

/// The always-visible entry to every command a saved record offers.
fn record_more_button(
    selector: String,
    id: HostId,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let open = weak.clone();
    components::icon_only_button(Icon::More, metrics)
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .tooltip(components::tooltip(copy::ux().home_card_more))
        .on_mouse_down(
            gpui::MouseButton::Left,
            move |event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let _ = open.update(cx, |view, cx| {
                    view.open_host_menu_at(id, event.position, window, cx);
                });
            },
        )
}

/// One host inside the list: who it is, what it dials, its group, when it was reached,
/// its state, and what can be done with it.
#[allow(clippy::too_many_arguments)]
fn host_row_element(
    host: &HostRowView,
    weak: &WeakEntity<ShelluneView>,
    row_height: Pixels,
    prefix: &'static str,
    query: &str,
    card: bool,
    metrics: Metrics,
    strings: &'static Strings,
    ux: &'static UxStrings,
) -> Stateful<Div> {
    let number = host.number;
    let id = host.id;
    let selected = host.selected;
    let cursor = host.cursor;
    let pick = weak.clone();
    let open_row = weak.clone();
    let menu_row = weak.clone();
    let state = if cursor || host.enter {
        ControlState::Selected
    } else {
        ControlState::Resting
    };
    // The checkbox shares the avatar's place without erasing the host's identity when
    // simply hovering the card: the avatar stays visible on card hover, and the checkbox
    // appears when pointing directly at the avatar tile or once a selection has started.
    let picking = selected || host.selecting;
    let avatar = super::host_avatar(
        host.name.as_ref(),
        host.monogram.as_ref(),
        host.platform.as_ref().map(SharedString::as_ref),
        selected,
        metrics,
    );
    let leading = div()
        .group(AVATAR_SELECT_GROUP)
        .relative()
        .flex_none()
        .child(if picking {
            avatar.opacity(0.0)
        } else {
            avatar.group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(0.0))
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    components::checkbox_target(selected, metrics)
                        .when(!picking, |boxed| {
                            boxed
                                .opacity(0.0)
                                .group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(1.0))
                        })
                        .id(SharedString::from(format!("hosts.select.{number}")))
                        .debug_selector(move || format!("hosts.select.{number}"))
                        .tooltip(components::tooltip(ux.hosts_select_start))
                        .on_click(move |_event, _window, cx| {
                            cx.stop_propagation();
                            let _ = pick.update(cx, |view, cx| view.toggle_host_selection(id, cx));
                        }),
                ),
        );
    // Beside the name a card carries only what belongs to the name: a live session's
    // pill. The protocol tag was always "SSH" on a card, and the warnings pushed the
    // name out of its own row, so a card said what was missing and never who it was.
    // On a card the warnings sit at its foot as compact badges instead.
    let beside = if card {
        host.open
            .then(|| card_live_pill(number, "hosts", metrics, ux).into_any_element())
    } else {
        (host.key_missing.is_some()
            || host.vault_missing.is_some()
            || host.credential_missing.is_some())
        .then(|| {
            let mut badges = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HALF))
                .min_w_0();
            if let Some((label, tip)) = host.key_missing.clone() {
                badges = badges.child(
                    div()
                        .id(SharedString::from(format!("hosts.key-missing.{number}")))
                        .debug_selector(move || format!("hosts.key-missing.{number}"))
                        .min_w_0()
                        .flex_shrink()
                        .tooltip(components::tooltip(tip))
                        .child(components::chip_within(label, Tone::Warning, metrics)),
                );
            }
            if let Some((label, tip)) = host.vault_missing.clone() {
                badges = badges.child(
                    div()
                        .id(SharedString::from(format!("hosts.vault-missing.{number}")))
                        .debug_selector(move || format!("hosts.vault-missing.{number}"))
                        .min_w_0()
                        .flex_shrink()
                        .tooltip(components::tooltip(tip))
                        .child(components::chip_within(label, Tone::Warning, metrics)),
                );
            }
            if let Some((label, tip)) = host.credential_missing.clone() {
                badges = badges.child(
                    div()
                        .id(SharedString::from(format!(
                            "hosts.credential-missing.{number}"
                        )))
                        .debug_selector(move || format!("hosts.credential-missing.{number}"))
                        .min_w_0()
                        .flex_shrink()
                        .tooltip(components::tooltip(tip))
                        .child(components::chip_within(label, Tone::Warning, metrics)),
                );
            }
            badges.into_any_element()
        })
    };
    // The same warnings as badges at a card's foot: one for each thing the record is
    // missing, in the tone and silhouette of the chip a row shows.
    let warnings = card.then(|| {
        let mut badges = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        if let Some((_, tip)) = host.key_missing.clone() {
            badges = badges.child(card_warning_badge(
                Icon::Key,
                tip,
                format!("hosts.key-missing.{number}"),
                metrics,
            ));
        }
        if let Some((_, tip)) = host.vault_missing.clone() {
            badges = badges.child(card_warning_badge(
                Icon::Lock,
                tip,
                format!("hosts.vault-missing.{number}"),
                metrics,
            ));
        }
        if let Some((_, tip)) = host.credential_missing.clone() {
            badges = badges.child(card_warning_badge(
                Icon::Key,
                tip,
                format!("hosts.credential-missing.{number}"),
                metrics,
            ));
        }
        badges.into_any_element()
    });
    let last = host
        .last
        .clone()
        .map(|last| (last, host.last_exact.clone().unwrap_or_default()));

    let card_tool_size = metrics.scale(CARD_TOOL_SIZE);
    let connect_button = record_action(
        id,
        format!("hosts.connect.{number}"),
        host.open,
        cursor || host.enter,
        card,
        weak,
        metrics,
        strings,
    );

    let frame = if card {
        card_frame(state, selected, host.open, metrics)
    } else {
        components::list_row_frame(state, metrics)
            // A picked row is a soft tint: picked rows sit next to each other, and an
            // outline on each of them would stack into a grid of borders.
            .when(selected, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
    };
    let frame = frame
        .h(row_height)
        .id(SharedString::from(format!("hosts.row.id.{number}")))
        .debug_selector(move || format!("{prefix}.{number}"))
        // A pressed card sinks a step, so a press is felt before the double press
        // that connects it lands.
        .when(card, |card| {
            card.active(|style| {
                style.bg(theme::swatch_over(palette::SURFACE_PRESSED, palette::CARD))
            })
        })
        // A single press points at the row; a double press opens it; a right press
        // offers every action on the record.
        .on_click(move |event, window, cx| {
            if event.click_count() >= 2 {
                let _ = open_row.update(cx, |view, cx| view.open_home_record(id, window, cx));
            } else {
                let _ = open_row.update(cx, |view, cx| view.point_at_host(id, cx));
            }
        })
        .on_mouse_down(
            gpui::MouseButton::Right,
            move |event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let _ = menu_row.update(cx, |view, cx| view.open_host_menu(id, event, window, cx));
            },
        );
    let text = row_text(
        host.name.clone(),
        host.target.clone(),
        true,
        beside,
        query,
        metrics,
    );
    let hint = host
        .enter
        .then(|| enter_keycap(format!("hosts.enter.{number}"), metrics, ux));
    let star = favorite_star(
        host.favorite,
        cursor,
        format!("hosts.favorite.{number}"),
        id,
        weak,
        metrics,
    )
    .when(card, |btn| btn.size(card_tool_size));
    let more = record_more_button(format!("hosts.more.{number}"), id, weak, metrics)
        .when(card, |btn| btn.size(card_tool_size));
    if card {
        let tools = card_tools(
            id,
            number,
            "hosts",
            weak,
            metrics,
            strings,
            strings.host_delete,
        );
        return frame
            .child(card_head(
                leading,
                text,
                format!("hosts.card.text.{number}"),
                card_tooltip_if_needed(&host.name, &host.target),
                star,
                more,
                metrics,
            ))
            .child(card_foot(
                card_facts(
                    number,
                    "hosts",
                    host.group.clone(),
                    &host.tags,
                    last,
                    warnings,
                    query,
                    metrics,
                ),
                hint,
                tools,
                connect_button,
                metrics,
            ));
    }
    frame
        .child(leading)
        .child(
            text.id(SharedString::from(format!("hosts.identity.{number}")))
                .debug_selector(move || format!("hosts.identity.{number}"))
                .tooltip(components::tooltip(format!(
                    "{}\n{}",
                    host.name, host.target
                ))),
        )
        .children(hint)
        .child(row_facts_and_actions(
            row_meta(
                number,
                "hosts",
                host.show_meta,
                host.group.clone(),
                last,
                host.open,
                query,
                metrics,
                ux,
            ),
            connect_button,
            metrics,
        ))
        .child(star)
        .child(more)
}

/// One saved connection of another protocol inside the list.
///
/// Its primary action and menu occupy the same columns as SSH hosts.
#[allow(clippy::too_many_arguments)]
fn connection_row_element(
    connection: &ConnectionRowView,
    weak: &WeakEntity<ShelluneView>,
    row_height: Pixels,
    query: &str,
    card: bool,
    metrics: Metrics,
    strings: &'static Strings,
    ux: &'static UxStrings,
) -> Stateful<Div> {
    let number = connection.number;
    let id = connection.id;
    let cursor = connection.cursor;
    let selected = connection.selected;
    let picking = selected || connection.selecting;
    let pick = weak.clone();
    let open_row = weak.clone();
    let menu_row = weak.clone();
    let state = if selected || cursor || connection.enter {
        ControlState::Selected
    } else {
        ControlState::Resting
    };
    let protocol = {
        let proto_marks = if query.is_empty() {
            Vec::new()
        } else {
            crate::app::palette::highlights(connection.protocol.as_ref(), query)
        };
        let proto_tag = if proto_marks.is_empty() {
            components::tag(connection.protocol.clone(), metrics)
        } else {
            highlighted_tag(connection.protocol.clone(), proto_marks, metrics)
        };
        let mut badges = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .min_w_0()
            .when(card && connection.open, |row| {
                row.child(card_live_pill(number, "hosts.connection", metrics, ux))
            })
            .child(proto_tag);
        // A card keeps its warnings for its foot, as a host card does, so the name and
        // the protocol are what its first line says.
        if let Some((label, tip)) = connection.vault_missing.clone().filter(|_| !card) {
            badges = badges.child(
                div()
                    .id(SharedString::from(format!(
                        "hosts.connection.vault-missing.{number}"
                    )))
                    .debug_selector(move || format!("hosts.connection.vault-missing.{number}"))
                    .min_w_0()
                    .flex_shrink()
                    .tooltip(components::tooltip(tip))
                    .child(components::chip_within(label, Tone::Warning, metrics)),
            );
        }
        if let Some((label, tip)) = connection.credential_missing.clone().filter(|_| !card) {
            badges = badges.child(
                div()
                    .id(SharedString::from(format!(
                        "hosts.connection.credential-missing.{number}"
                    )))
                    .debug_selector(move || format!("hosts.connection.credential-missing.{number}"))
                    .min_w_0()
                    .flex_shrink()
                    .tooltip(components::tooltip(tip))
                    .child(components::chip_within(label, Tone::Warning, metrics)),
            );
        }
        badges.into_any_element()
    };
    let warnings = card.then(|| {
        let mut badges = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        if let Some((_, tip)) = connection.vault_missing.clone() {
            badges = badges.child(card_warning_badge(
                Icon::Lock,
                tip,
                format!("hosts.connection.vault-missing.{number}"),
                metrics,
            ));
        }
        if let Some((_, tip)) = connection.credential_missing.clone() {
            badges = badges.child(card_warning_badge(
                Icon::Key,
                tip,
                format!("hosts.connection.credential-missing.{number}"),
                metrics,
            ));
        }
        badges.into_any_element()
    });
    let card_tool_size = metrics.scale(CARD_TOOL_SIZE);
    let connect_button = record_action(
        id,
        format!("hosts.connection.connect.{number}"),
        connection.open,
        cursor || connection.enter,
        card,
        weak,
        metrics,
        strings,
    );
    let frame = if card {
        card_frame(state, selected, connection.open, metrics)
    } else {
        components::list_row_frame(state, metrics)
    };
    let frame = frame
        .h(row_height)
        .id(SharedString::from(format!("hosts.connection.id.{number}")))
        .debug_selector(move || format!("hosts.connection.{number}"))
        // A pressed card sinks a step, so a press is felt before the double press
        // that connects it lands.
        .when(card, |card| {
            card.active(|style| {
                style.bg(theme::swatch_over(palette::SURFACE_PRESSED, palette::CARD))
            })
        })
        // A single press points at the row; a double press connects it; a right press
        // opens the record's menu.
        .on_click(move |event, window, cx| {
            if event.click_count() >= 2 {
                let _ = open_row.update(cx, |view, cx| view.open_home_record(id, window, cx));
            } else {
                let _ = open_row.update(cx, |view, cx| view.point_at_host(id, cx));
            }
        })
        .on_mouse_down(
            gpui::MouseButton::Right,
            move |event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let _ = menu_row.update(cx, |view, cx| view.open_host_menu(id, event, window, cx));
            },
        );
    let avatar = super::host_avatar(
        connection.name.as_ref(),
        connection.monogram.as_ref(),
        None,
        false,
        metrics,
    );
    let leading = div()
        .id(SharedString::from(format!(
            "hosts.connection.leading.{number}"
        )))
        .relative()
        .flex_none()
        .group(AVATAR_SELECT_GROUP)
        .child(if picking {
            avatar.opacity(0.0)
        } else {
            avatar.group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(0.0))
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    components::checkbox_target(selected, metrics)
                        .when(!picking, |boxed| {
                            boxed
                                .opacity(0.0)
                                .group_hover(AVATAR_SELECT_GROUP, |style| style.opacity(1.0))
                        })
                        .id(SharedString::from(format!(
                            "hosts.connection.select.{number}"
                        )))
                        .debug_selector(move || format!("hosts.connection.select.{number}"))
                        .tooltip(components::tooltip(ux.hosts_select_start))
                        .on_click(move |_event, _window, cx| {
                            cx.stop_propagation();
                            let _ = pick.update(cx, |view, cx| view.toggle_host_selection(id, cx));
                        }),
                ),
        );
    let text = row_text(
        connection.name.clone(),
        connection.target.clone(),
        true,
        Some(protocol),
        query,
        metrics,
    );
    let last = connection
        .last
        .clone()
        .map(|last| (last, connection.last_exact.clone().unwrap_or_default()));
    let hint = connection
        .enter
        .then(|| enter_keycap(format!("hosts.connection.enter.{number}"), metrics, ux));
    let star = favorite_star(
        connection.favorite,
        cursor,
        format!("hosts.connection.favorite.{number}"),
        id,
        weak,
        metrics,
    )
    .when(card, |btn| btn.size(card_tool_size));
    let more = record_more_button(format!("hosts.connection.more.{number}"), id, weak, metrics)
        .when(card, |btn| btn.size(card_tool_size));
    if card {
        let tools = card_tools(
            id,
            number,
            "hosts.connection",
            weak,
            metrics,
            strings,
            strings.connection_delete,
        );
        return frame
            .child(card_head(
                leading,
                text,
                format!("hosts.connection.card.text.{number}"),
                card_tooltip_if_needed(&connection.name, &connection.target),
                star,
                more,
                metrics,
            ))
            .child(card_foot(
                card_facts(
                    number,
                    "hosts.connection",
                    connection.group.clone(),
                    &[],
                    last,
                    warnings,
                    query,
                    metrics,
                ),
                hint,
                tools,
                connect_button,
                metrics,
            ));
    }
    frame
        .child(leading)
        .child(
            text.id(SharedString::from(format!(
                "hosts.connection.identity.{number}"
            )))
            .debug_selector(move || format!("hosts.connection.identity.{number}"))
            .tooltip(components::tooltip(format!(
                "{}\n{}",
                connection.name, connection.target
            ))),
        )
        .children(hint)
        .child(row_facts_and_actions(
            row_meta(
                number,
                "hosts.connection",
                connection.show_meta,
                connection.group.clone(),
                last,
                connection.open,
                query,
                metrics,
                ux,
            ),
            connect_button,
            metrics,
        ))
        .child(star)
        .child(more)
}

/// The frame of one record's card: a white sheet in the light, the panel layer in the
/// dark, with the keyboard's card outlined in the accent, a live session gently rimmed
/// in the positive tone, and a picked card tinted.
fn card_frame(state: ControlState, picked: bool, open: bool, metrics: Metrics) -> Div {
    let chosen = state != ControlState::Resting;
    let fill = if picked {
        theme::swatch(palette::ACCENT_TINT)
    } else if chosen {
        theme::swatch_over(palette::SURFACE_SELECTED, palette::CARD)
    } else {
        theme::swatch(palette::CARD)
    };
    let edge = if chosen {
        theme::swatch(palette::ACCENT)
    } else if open && !picked {
        theme::faded(theme::swatch(palette::POSITIVE), 0.38)
    } else {
        theme::swatch(palette::BORDER)
    };
    div()
        .group(components::ROW_GROUP)
        .relative()
        .flex()
        .flex_col()
        .justify_between()
        .flex_1()
        .min_w_0()
        .px(metrics.scale(spacing::SNUG))
        .py(metrics.scale(spacing::SNUG))
        .rounded(px(radius::LARGE))
        .bg(fill)
        .border_1()
        .border_color(edge)
        .when(!picked && !chosen, |card| {
            card.elevation(theme::Elevation::Raised)
        })
        .cursor_pointer()
        .when(!picked && !chosen, |card| {
            card.hover(|style| {
                style
                    .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::CARD))
                    // The pointer's card takes the accent at its edge: a grid of grey
                    // frames gives the eye nothing to land on, and the one card a
                    // press or a double press will act on should say so itself.
                    .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.55))
                    // The card under the pointer lifts a little off the page.
                    .elevation(theme::Elevation::Raised)
            })
        })
}

/// Routes and domains always get a full tooltip, even on a narrow card.
fn card_tooltip_if_needed(name: &str, target: &str) -> Option<String> {
    (name.chars().count() > CARD_TOOLTIP_NAME_CHARS
        || target.contains(['→', '\\'])
        || target.chars().count() > CARD_TOOLTIP_TARGET_CHARS)
        .then(|| format!("{name}\n{target}"))
}

/// The head of a card: the tile, the name and address, the favourite star and the menu.
/// Hovering keeps every element in place so resting and hovered states read as one object.
fn card_head(
    leading: impl IntoElement,
    text: Div,
    id: String,
    whole: Option<String>,
    star: Stateful<Div>,
    more: Stateful<Div>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT + 2.0))
        .w_full()
        .min_w_0()
        .child(leading)
        .child(
            div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .flex()
                .flex_1()
                .min_w_0()
                .when_some(whole, |el, whole| {
                    el.tooltip(components::tooltip(SharedString::from(whole)))
                })
                .child(text.w_full()),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HALF))
                .child(star)
                .child(more),
        )
}

/// Cards keep their actions visible even when the pointer is elsewhere.
fn card_tools(
    id: HostId,
    number: usize,
    prefix: &'static str,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
    strings: &'static Strings,
    delete_label: &'static str,
) -> Div {
    let edit = weak.clone();
    let duplicate = weak.clone();
    let delete = weak.clone();
    let size = metrics.scale(CARD_TOOL_SIZE);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::HAIRLINE))
        .child(
            components::icon_only_button(Icon::Pencil, metrics)
                .size(size)
                .id(SharedString::from(format!("{prefix}.edit.{number}")))
                .debug_selector(move || format!("{prefix}.edit.{number}"))
                .tooltip(components::tooltip(strings.host_edit))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = edit.update(cx, |view, cx| view.edit_saved_connection(id, cx));
                }),
        )
        .child(
            components::icon_only_button(Icon::Copy, metrics)
                .size(size)
                .id(SharedString::from(format!("{prefix}.duplicate.{number}")))
                .debug_selector(move || format!("{prefix}.duplicate.{number}"))
                .tooltip(components::tooltip(strings.connection_duplicate))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ =
                        duplicate.update(cx, |view, cx| view.duplicate_saved_connection(id, cx));
                }),
        )
        .child(
            components::danger_icon_button(Icon::Trash, metrics)
                .size(size)
                .id(SharedString::from(format!("{prefix}.delete.{number}")))
                .debug_selector(move || format!("{prefix}.delete.{number}"))
                .tooltip(components::tooltip(delete_label))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = delete.update(cx, |view, cx| view.ask_delete_host(id, cx));
                }),
        )
}

/// The foot of a card: its facts on the left and its tools and Connect on the right in
/// a non-overlapping layout separated from the head by a quiet hairline. Metadata stays
/// visible on hover and keyboard focus instead of being wiped out by an overlay.
fn card_foot(
    facts: Div,
    hint: Option<Stateful<Div>>,
    tools: Div,
    connect: Stateful<Div>,
    metrics: Metrics,
) -> Div {
    let actions = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .gap(metrics.scale(spacing::HAIRLINE))
        .children(hint)
        .child(tools)
        .child(connect);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.scale(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .pt(metrics.scale(spacing::TIGHT))
        .border_t_1()
        .border_color(theme::faded(theme::swatch(palette::BORDER), 0.6))
        .child(facts)
        .child(actions)
}

/// The live-session pill shown beside a connected record's title on a card.
fn card_live_pill(
    number: usize,
    prefix: &'static str,
    metrics: Metrics,
    ux: &'static UxStrings,
) -> Stateful<Div> {
    let connected_label =
        copy::session_state_label(&SessionState::Connected, copy::Locale::current());
    div()
        .id(SharedString::from(format!("{prefix}.state.{number}")))
        .debug_selector(move || format!("{prefix}.state.{number}"))
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::HALF))
        .h(metrics.scale(TAG_HEIGHT))
        .px(metrics.scale(spacing::NARROW))
        .rounded_full()
        .bg(theme::swatch(palette::POSITIVE_TINT))
        .border_1()
        .border_color(theme::faded(theme::swatch(palette::POSITIVE), 0.28))
        .text_size(metrics.caption_size())
        .font_weight(metrics.medium_weight())
        .text_color(theme::swatch(palette::POSITIVE))
        .tooltip(components::tooltip(ux.hosts_status_connected))
        .child(components::status_dot(Tone::Positive, metrics))
        .child(components::line_text(connected_label))
}

/// One warning of a card, as a round badge in the warning tone: the drawing says what
/// is missing and the tooltip says it in words.
///
/// A card shows many hosts at once, and the full chip on every one of them left each
/// card with a warning and no name. The badge keeps the tone and the silhouette of that
/// chip - a tinted disc with an edge - and gives the name back its row.
fn card_warning_badge(
    icon: Icon,
    tip: SharedString,
    selector: String,
    metrics: Metrics,
) -> Stateful<Div> {
    let ink = theme::swatch(palette::WARNING);
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(CARD_WARNING_SIZE))
        .rounded_full()
        .bg(theme::swatch(palette::WARNING_TINT))
        .border_1()
        .border_color(theme::faded(ink, 0.28))
        .tooltip(components::tooltip(tip))
        .child(icons::icon(icon, metrics.scale(CARD_WARNING_ICON), ink))
}

/// The quiet facts at a card's foot: the group tag and when it was last reached.
/// Keeping the live-session pill in the card header leaves the footer plenty of room so
/// neither the group tag nor the relative timestamp is ever clipped by the action bar.
#[allow(clippy::too_many_arguments)]
fn card_facts(
    number: usize,
    prefix: &'static str,
    group: Option<SharedString>,
    tags: &[SharedString],
    last: Option<(SharedString, SharedString)>,
    warnings: Option<AnyElement>,
    query: &str,
    metrics: Metrics,
) -> Div {
    let mut facts = div()
        .flex()
        .flex_1()
        .items_center()
        .gap(metrics.scale(spacing::NARROW))
        .min_w_0()
        .overflow_hidden()
        .children(group.map(|group| {
            let marks = if query.is_empty() {
                Vec::new()
            } else {
                crate::app::palette::highlights(group.as_ref(), query)
            };
            let pill = if marks.is_empty() {
                components::tag(group, metrics)
            } else {
                highlighted_tag(group, marks, metrics)
            };
            pill.flex_shrink()
                .min_w(metrics.scale(CARD_TAG_MIN_WIDTH))
                .max_w(metrics.scale(CARD_TAG_MAX_WIDTH))
                .debug_selector(move || format!("{prefix}.tag.{number}"))
        }));
    const HOST_TAG_MAX_WIDTH: f32 = 84.0;
    for (tag_idx, tag) in tags.iter().take(2).enumerate() {
        facts = facts.child(
            components::tag(SharedString::from(format!("#{tag}")), metrics)
                .flex_shrink()
                .max_w(metrics.scale(HOST_TAG_MAX_WIDTH))
                .debug_selector(move || format!("{prefix}.host_tag.{number}.{tag_idx}")),
        );
    }
    if tags.len() > 2 {
        let extra = tags.len() - 2;
        facts = facts
            .child(components::tag(SharedString::from(format!("+{extra}")), metrics).flex_none());
    }
    facts
        .children(last.map(|(last, exact)| {
            div()
                .id(SharedString::from(format!("{prefix}.last.{number}")))
                .debug_selector(move || format!("{prefix}.last.{number}"))
                .flex_shrink()
                .min_w_0()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .tooltip(components::tooltip(exact))
                .child(
                    icons::icon(
                        Icon::Clock,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_PLACEHOLDER),
                    )
                    .flex_none(),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(components::line_text(last)),
                )
        }))
        // The warnings come last, so a card reads group, time, then what it lacks.
        .children(warnings)
}

/// The keycap a row shows while Enter in the search opens it, named by its tooltip.
fn enter_keycap(selector: String, metrics: Metrics, ux: &'static UxStrings) -> Stateful<Div> {
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex_none()
        .tooltip(components::tooltip(ux.home_enter_first_hint))
        .child(components::kbd(ux.home_quick_enter, metrics))
}

/// The edge of a row's favourite star target, before zoom.
const STAR_TARGET_SIZE: f32 = 26.0;

/// The favourite mark of a row: a filled star that stays in view on a favourite, an
/// outline that appears with the pointer or the keyboard cursor on any other (R1).
///
/// The press stops at the star, so marking a host never also points at or opens it.
fn favorite_star(
    favorite: bool,
    cursor: bool,
    selector: String,
    id: HostId,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
) -> Stateful<Div> {
    let ux = copy::ux();
    let hover = theme::swatch(palette::SURFACE_HOVER);
    let toggled = weak.clone();
    let element_id = SharedString::from(selector.clone());
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(STAR_TARGET_SIZE))
        .rounded(px(radius::SMALL))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .when(!favorite && !cursor, |star| {
            star.opacity(0.0)
                .group_hover(components::ROW_GROUP, |style| style.opacity(1.0))
        })
        .child(icons::icon(
            if favorite {
                Icon::StarFilled
            } else {
                Icon::Star
            },
            metrics.small_icon_size(),
            theme::swatch(if favorite {
                palette::ACCENT
            } else {
                palette::TEXT_SECONDARY
            }),
        ))
        .id(element_id)
        .debug_selector(move || selector.clone())
        .tooltip(components::tooltip(if favorite {
            ux.favorite_remove
        } else {
            ux.favorite_add
        }))
        .on_click(move |_event, _window, cx| {
            cx.stop_propagation();
            let _ = toggled.update(cx, |view, cx| view.toggle_favorite(id, cx));
        })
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

    pub fn clear() {
        DRAWN.with(|drawn| drawn.borrow_mut().clear());
    }

    pub fn ranges_of(text: &str) -> Option<Vec<std::ops::Range<usize>>> {
        DRAWN.with(|drawn| {
            drawn
                .borrow()
                .iter()
                .rev()
                .find(|(_, candidate, _)| candidate == text)
                .map(|(_, _, ranges)| ranges.clone())
        })
    }

    pub fn tag_ranges_of(text: &str) -> Option<Vec<std::ops::Range<usize>>> {
        DRAWN.with(|drawn| {
            drawn
                .borrow()
                .iter()
                .rev()
                .find(|(is_tag, candidate, _)| *is_tag && candidate == text)
                .map(|(_, _, ranges)| ranges.clone())
        })
    }
}

#[cfg(test)]
mod grid_tests {
    use super::grid_line;

    #[test]
    fn records_fill_lines_of_the_column_count_and_a_short_last_line_ends_the_grid() {
        assert_eq!(grid_line(0, 7, 3), 0..3);
        assert_eq!(grid_line(1, 7, 3), 3..6);
        assert_eq!(grid_line(2, 7, 3), 6..7);
        assert!(grid_line(0, 0, 3).is_empty());
        assert_eq!(grid_line(1, 2, 1), 1..2);
    }
}
