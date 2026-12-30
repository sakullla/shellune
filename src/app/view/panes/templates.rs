//! Manage the active window's tab layout independently of startup recovery.
//! A template holds only pane references. Even multiple copies of one layout
//! receive disjoint tab and pane ids before joining the shared workspace.
use std::{collections::HashMap, path::PathBuf};

use gpui::prelude::*;
use gpui::{
    Bounds, Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, SharedString,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, div, px, size,
};
use shellune_core::{
    HostId, PaneId, PaneNode, PaneTarget, PanelConfig, ProtocolKind, SplitAxis, WindowWorkspace,
    WorkspaceSnapshot, WorkspaceTab,
};
use shellune_storage::templates::{LayoutTemplate, TemplateError, Templates};

use crate::app::{
    components::{self, Variant},
    copy::Locale,
    text_field::TextField,
    theme::{self, Metrics, Tone, palette, radius, spacing},
    view::ShelluneView,
};

#[derive(Clone, Copy)]
struct Words(Locale);

impl Words {
    fn get(self, en: &'static str, zh: &'static str) -> &'static str {
        match self.0 {
            Locale::English => en,
            Locale::Chinese => zh,
        }
    }

    fn title(self) -> &'static str {
        self.get("Layout templates", "布局模板")
    }

    fn problem(self, error: TemplateError) -> String {
        match error {
            TemplateError::InvalidName => self
                .get("Enter a template name.", "请输入模板名称。")
                .into(),
            TemplateError::Duplicate => self
                .get(
                    "Name already used. Choose another name.",
                    "名称已存在，请换一个名称。",
                )
                .into(),
            TemplateError::Changed => self
                .get(
                    "Template changed. Reopen the manager to refresh.",
                    "模板已更改，请重新打开模板管理窗口。",
                )
                .into(),
            TemplateError::Storage(reason) => format!(
                "{} {reason}",
                self.get("Cannot access templates.", "无法读写模板。")
            ),
        }
    }
}

/// Snapshot only display names and stable references, never credentials,
/// terminal-generated titles, environment variables, command arguments or output.
struct Source {
    layout: Option<WorkspaceSnapshot>,
    labels: HashMap<HostId, (PaneTarget, String)>,
    temporary: Vec<String>,
}

impl Source {
    fn capture(view: &ShelluneView) -> Result<Self, String> {
        // Other windows can edit or remove saved hosts while this window has
        // live sessions. Resolve against storage just as a fresh window does.
        let book = view.store.load().map_err(|err| err.to_string())?;
        let labels = book
            .records()
            .into_iter()
            .map(|record| {
                let id = record.id();
                let target = match record.protocol() {
                    ProtocolKind::Ssh => PaneTarget::remote(id),
                    ProtocolKind::Rdp => PaneTarget::rdp(id),
                    ProtocolKind::Vnc => PaneTarget::vnc(id),
                    ProtocolKind::Serial => PaneTarget::serial(id),
                    ProtocolKind::Telnet => PaneTarget::telnet(id),
                };
                (
                    id,
                    (
                        target,
                        format!(
                            "{} · {} · {}",
                            record.protocol().label(),
                            record.name(),
                            record.target()
                        ),
                    ),
                )
            })
            .collect();
        let mut source = Source {
            layout: None,
            labels,
            temporary: Vec::new(),
        };
        if view.workspace.layout().has_tabs() {
            let window = view.workspace.capture_window_workspace(None)?;
            let mut tabs = Vec::new();
            for tab in window.tabs() {
                // An unsaved target has no durable address. Only its position
                // survives; the user sees the omitted target before saving.
                let before = source.temporary.len();
                let root = map_tree(tab.root(), &mut |id, target| {
                    if let Some(host) = target.host()
                        && !source.known(target)
                    {
                        let info = view
                            .unsaved
                            .iter()
                            .find(|(_, record)| record.id() == host)
                            .map(|(_, record)| record.target())
                            .unwrap_or_else(|| tab.title().to_owned());
                        source.temporary.push(info);
                        return (id, PaneTarget::remote(HostId::new()));
                    }
                    (id, target.clone())
                });
                // A temporary connection's automatic title may contain its address.
                let title = if source.temporary.len() == before {
                    tab.title()
                } else {
                    "—"
                };
                let mut saved =
                    WorkspaceTab::with_id(tab.id(), title, root).map_err(|err| err.to_string())?;
                copy_tab_fields(tab, &mut saved, tab.active_pane());
                tabs.push(saved);
            }
            let mut layout = WorkspaceSnapshot::new(tabs, PanelConfig::default())
                .map_err(|err| err.to_string())?;
            layout.set_active_tab(window.active_tab());
            source.layout = Some(layout);
        }
        Ok(source)
    }

    fn known(&self, target: &PaneTarget) -> bool {
        target.host().is_none_or(|id| {
            self.labels
                .get(&id)
                .is_some_and(|(current, _)| current == target)
        })
    }
}

fn map_tree(
    node: &PaneNode,
    map: &mut impl FnMut(PaneId, &PaneTarget) -> (PaneId, PaneTarget),
) -> PaneNode {
    match node {
        PaneNode::Leaf { pane } => {
            let (id, target) = map(pane.id(), pane.target());
            PaneNode::leaf_with_id(id, target, pane.mode())
        }
        PaneNode::Split {
            axis,
            ratio,
            first,
            second,
        } => PaneNode::Split {
            axis: *axis,
            ratio: *ratio,
            first: Box::new(map_tree(first, map)),
            second: Box::new(map_tree(second, map)),
        },
    }
}

fn copy_tab_fields(tab: &WorkspaceTab, copy: &mut WorkspaceTab, active: Option<PaneId>) {
    copy.set_custom_title(tab.custom_title());
    copy.set_accent(tab.accent());
    copy.set_active_pane(active);
}

fn instantiate(
    template: &WorkspaceSnapshot,
    replacements: &HashMap<PaneId, PaneTarget>,
    book: &shellune_storage::HostBook,
) -> Result<WorkspaceSnapshot, String> {
    let mut tabs = Vec::new();
    let mut active_tab = None;
    for tab in template.tabs() {
        let mut active_pane = None;
        let tree = map_tree(tab.root(), &mut |id, target| {
            let fresh = PaneId::new();
            if Some(id) == tab.active_pane() {
                active_pane = Some(fresh);
            }
            let target = replacements.get(&id).unwrap_or(target);
            // The workspace restore callback only checks ids. A reused id
            // belonging to a different protocol must also stay unavailable.
            if let Some(host) = target.host()
                && let Some(current) = book.connection(host)
                && Some(current.protocol()) != target.protocol()
            {
                return (fresh, PaneTarget::remote(HostId::new()));
            }
            (fresh, target.clone())
        });
        let mut copy = WorkspaceTab::new(tab.title(), tree).map_err(|err| err.to_string())?;
        if Some(tab.id()) == template.active_tab() {
            active_tab = Some(copy.id());
        }
        copy_tab_fields(tab, &mut copy, active_pane);
        tabs.push(copy);
    }
    let mut window =
        WindowWorkspace::new(tabs, PanelConfig::default()).map_err(|err| err.to_string())?;
    window.set_active_tab(active_tab);
    WorkspaceSnapshot::from_windows(vec![window]).map_err(|err| err.to_string())
}

/// Opens a restored layout snapshot in an additional window, preserving source
/// window persistence settings, secrets, MCP state, and preferences (R8).
fn open_snapshot_in_new_window(
    root: PathBuf,
    secrets: std::sync::Arc<dyn shellune_storage::SecretStore>,
    online: bool,
    prefs: shellune_storage::Preferences,
    persist: bool,
    snapshot: WorkspaceSnapshot,
    cx: &mut gpui::App,
) -> Result<(), String> {
    let handle = crate::app::open_additional_window(cx, root, Some(secrets), None, online)?;
    handle
        .update(cx, |view, window, cx| {
            if !persist {
                // Keep unreadable startup data intact across edits and quit.
                // Registration publishes an empty layout for a new window.
                // AppHub uses that fallback on quit even with persistence off.
                view.layout_persist = false;
                view.hub_workspaces
                    .borrow_mut()
                    .retain(|(_, id, _)| *id != handle.window_id());
            }
            view.apply_hub_broadcast(
                crate::app::hub::HubBroadcast::Preferences(Box::new(prefs)),
                cx,
            );
            let restored = snapshot.restore(|id| view.book.contains_connection(id));
            if let Some(restored_window) = restored.windows().first() {
                view.workspace.install_restored_window(restored_window);
                view.show_layout_tab(window, cx);
                view.checkpoint_layout();
            }
        })
        .map_err(|e| e.to_string())
}

impl ShelluneView {
    pub(in crate::app::view) fn templates_title(&self) -> &'static str {
        Words(self.workspace.locale()).title()
    }

    /// Safely instantiates a saved layout template from the command palette (R8).
    ///
    /// Installs in-place only when the current window has zero open tabs or active
    /// sessions; otherwise opens the template in an additional window so existing
    /// live sessions are never orphaned.
    pub(in crate::app::view) fn apply_layout_template(
        &mut self,
        template: LayoutTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.templates_title();
        let snapshot = match instantiate(&template.layout, &HashMap::new(), &self.book) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.toast(Tone::Warning, title, Some(err), cx);
                return;
            }
        };
        let has_existing_sessions = !self.workspace.layout().tabs().is_empty()
            || !self.workspace.tab_anchors().is_empty()
            || !self.attempts.is_empty()
            || self
                .workspace
                .sessions()
                .items()
                .iter()
                .any(|s| !self.is_closed(s.id()));
        if !has_existing_sessions {
            let restored = snapshot.restore(|id| self.book.contains_connection(id));
            if let Some(restored_window) = restored.windows().first() {
                self.workspace.install_restored_window(restored_window);
                self.show_layout_tab(window, cx);
                self.checkpoint_layout();
            }
            return;
        }
        let persist = self.layout_persist;
        if persist {
            self.publish_own_workspace_to_hub();
        }
        let root = self.store.root().to_path_buf();
        let secrets = self.secrets.clone();
        let online = self.mcp.online;
        let prefs = self.current_preferences();
        let origin = cx.entity().downgrade();
        cx.defer(move |cx| {
            if let Err(err) =
                open_snapshot_in_new_window(root, secrets, online, prefs, persist, snapshot, cx)
            {
                let _ = origin.update(cx, |view, cx| {
                    view.toast(Tone::Warning, title, Some(err), cx);
                });
            }
        });
    }

    pub(in crate::app::view) fn open_templates(&self, cx: &mut Context<Self>) {
        let origin = cx.entity().downgrade();
        let words = Words(self.workspace.locale());
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(720.), px(520.)),
                cx,
            ))),
            window_min_size: Some(size(px(540.), px(380.))),
            titlebar: Some(TitlebarOptions {
                title: Some(words.title().into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // Opening a window can render immediately. Release the source view first.
        cx.defer(move |cx| {
            let parent = origin.clone();
            if let Err(err) = cx.open_window(options, move |window, cx| {
                let manager = cx.new(|cx| Manager::new(parent, words, cx));
                window.focus(&manager.read(cx).focus);
                manager
            }) {
                let _ = origin.update(cx, |view, cx| {
                    view.toast(Tone::Warning, words.title(), Some(err.to_string()), cx);
                });
            }
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    List,
    Save,
    Preview(usize),
    Rename(usize),
    Delete(usize),
    Choose(usize, PaneId),
}

struct Manager {
    origin: WeakEntity<ShelluneView>,
    words: Words,
    metrics: Metrics,
    root: PathBuf,
    source: Source,
    library: Templates,
    page: Page,
    name: Entity<TextField>,
    focus: FocusHandle,
    replacements: HashMap<PaneId, PaneTarget>,
    error: Option<String>,
    writing: bool,
}

impl Manager {
    fn new(origin: WeakEntity<ShelluneView>, words: Words, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextField::new(words.get("Template name", "模板名称"), cx));
        let owner = cx.entity().downgrade();
        name.update(cx, |field, _| {
            field.on_submit(move |name, _, app| {
                let _ = owner.update(app, |this, cx| this.submit_name(name, cx));
                false
            });
        });
        let mut manager = Self {
            origin,
            words,
            metrics: theme::metrics(),
            root: PathBuf::new(),
            source: Source {
                layout: None,
                labels: HashMap::new(),
                temporary: Vec::new(),
            },
            library: Templates::default(),
            page: Page::List,
            name,
            focus: cx.focus_handle(),
            replacements: HashMap::new(),
            error: None,
            writing: false,
        };
        if let Some(view) = manager.origin.upgrade() {
            let view = view.read(cx);
            manager.root = view.store.root().to_path_buf();
            manager.metrics = view.metrics();
            match Source::capture(view) {
                Ok(source) => manager.source = source,
                Err(error) => manager.error = Some(error),
            }
            match Templates::load(&manager.root) {
                Ok(library) => manager.library = library,
                Err(err) => manager.error = Some(words.problem(err)),
            }
        } else {
            manager.error = Some(
                words
                    .get("Source window closed.", "来源窗口已关闭。")
                    .into(),
            );
        }
        manager
    }

    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        self.error = None;
        if page == Page::List {
            self.replacements.clear();
        }
        if matches!(page, Page::Save | Page::Rename(_)) {
            let name = if let Page::Rename(index) = page {
                self.library.entries()[index].name.clone()
            } else {
                String::new()
            };
            self.name.update(cx, |field, cx| field.set_text(name, cx));
            window.focus(self.name.read(cx).focus_handle());
        } else {
            window.focus(&self.focus);
        }
        self.page = page;
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = match self.page {
            Page::List => {
                window.remove_window();
                return;
            }
            Page::Rename(i) | Page::Delete(i) | Page::Choose(i, _) => Page::Preview(i),
            _ => Page::List,
        };
        self.navigate(page, window, cx);
    }

    fn submit_name(&mut self, name: String, cx: &mut Context<Self>) {
        // Omitted connections require an explicit click on the labelled button.
        if self.page == Page::Save && !self.source.temporary.is_empty() {
            return;
        }
        if matches!(self.page, Page::Save | Page::Rename(_)) {
            self.persist(name, cx);
        }
    }

    fn persist(&mut self, name: String, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        let name = name.trim().to_owned();
        let (old, next) = match self.page {
            Page::Save => {
                let Some(layout) = self.source.layout.clone() else {
                    return;
                };
                (None, Some(LayoutTemplate { name, layout }))
            }
            Page::Rename(i) => {
                let entry = self.library.entries()[i].clone();
                let renamed = LayoutTemplate {
                    name,
                    ..entry.clone()
                };
                (Some(entry), Some(renamed))
            }
            Page::Delete(i) => (Some(self.library.entries()[i].clone()), None),
            _ => return,
        };
        self.writing = true;
        self.error = None;
        cx.notify();
        let root = self.root.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Templates::update(&root, old.as_ref(), next) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.writing = false;
                match result {
                    Ok(library) => {
                        this.library = library;
                        this.page = Page::List;
                        this.replacements.clear();
                    }
                    Err(error) => this.error = Some(this.words.problem(error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open(&self, index: usize, cx: &mut Context<Self>) -> Result<(), String> {
        let entry = &self.library.entries()[index];
        let library = Templates::load(&self.root).map_err(|e| self.words.problem(e))?;
        if !library.entries().contains(entry) {
            return Err(self.words.problem(TemplateError::Changed));
        }
        let source = self.origin.upgrade().ok_or_else(|| {
            self.words
                .get("Source window closed.", "来源窗口已关闭。")
                .to_owned()
        })?;
        let view = source.read(cx);
        let book = view.store.load().map_err(|err| err.to_string())?;
        let snapshot = instantiate(&entry.layout, &self.replacements, &book)?;
        let persist = view.layout_persist;
        if persist {
            view.publish_own_workspace_to_hub();
        }
        let secrets = view.secrets.clone();
        let online = view.mcp.online;
        let prefs = view.current_preferences();
        open_snapshot_in_new_window(
            self.root.clone(),
            secrets,
            online,
            prefs,
            persist,
            snapshot,
            cx,
        )
    }
    fn button(
        &self,
        id: impl Into<String>,
        label: &'static str,
        variant: Variant,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::Stateful<Div> {
        let id = id.into();
        components::compact_button(label, variant, self.metrics)
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.writing {
                    run(this, window, cx);
                }
            }))
    }

    fn list(&self, mut body: Div, cx: &mut Context<Self>) -> Div {
        let words = self.words;
        if self.library.entries().is_empty() {
            return body.child(self.note(words.get(
                "No templates yet. Save a window with open tabs to reuse its layout.",
                "暂无模板。保存当前窗口中已打开的标签和分屏，即可稍后复用。",
            )));
        }
        for (index, entry) in self.library.entries().iter().enumerate() {
            let count = entry.layout.tabs().len();
            body = body.child(
                self.row()
                    .child(self.label(entry.name.clone()))
                    .child(self.note(format!("{count} {}", words.get("tabs", "个标签"))))
                    .child(self.button(
                        format!("templates.preview.{index}"),
                        words.get("Preview", "预览"),
                        Variant::Ghost,
                        cx,
                        move |this, window, cx| this.navigate(Page::Preview(index), window, cx),
                    )),
            );
        }
        body
    }

    fn row(&self) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(self.metrics.scale(spacing::TIGHT))
            .px(self.metrics.scale(spacing::SNUG))
            .py(self.metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::CARD))
    }

    fn note(&self, text: impl Into<SharedString>) -> Div {
        div()
            .flex_none()
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .text_size(self.metrics.label_size())
            .child(text.into())
    }

    fn label(&self, text: String) -> Div {
        div()
            .min_w_0()
            .flex_1()
            .truncate()
            .child(components::line_text(text))
    }

    fn preview(&self, layout: &WorkspaceSnapshot, mut body: Div, cx: &mut Context<Self>) -> Div {
        for (index, tab) in layout.tabs().iter().enumerate() {
            let active = layout.active_tab() == Some(tab.id());
            body = body.child(
                self.row()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.label(format!(
                        "{}   {}",
                        index + 1,
                        tab.custom_title().unwrap_or_else(|| tab.title())
                    )))
                    .when(active, |row| {
                        row.child(self.note(self.words.get("Active tab", "当前标签")))
                    }),
            );
            body = body.child(self.tree(tab.root(), tab.active_pane(), cx));
        }
        body
    }

    fn tree(&self, node: &PaneNode, active: Option<PaneId>, cx: &mut Context<Self>) -> Div {
        let words = self.words;
        match node {
            PaneNode::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let axis = match axis {
                    SplitAxis::LeftRight => words.get("Left / right", "左右分屏"),
                    SplitAxis::TopBottom => words.get("Top / bottom", "上下分屏"),
                };
                let share = (ratio.first_fraction() * 100.).round() as u32;
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .pl(self.metrics.scale(spacing::SNUG))
                    .border_l_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(self.note(format!("{axis} · {share}% / {}%", 100 - share)))
                    .child(self.tree(first, active, cx))
                    .child(self.tree(second, active, cx))
            }
            PaneNode::Leaf { pane } => {
                let id = pane.id();
                let target = self.replacements.get(&id).unwrap_or_else(|| pane.target());
                let label = if let Some(host) = target.host() {
                    self.source
                        .labels
                        .get(&host)
                        .filter(|(stored, _)| stored == target)
                        .map(|(_, name)| name.clone())
                        .unwrap_or_else(|| {
                            words
                                .get("Empty slot · choose a host", "空位 · 待重新选择主机")
                                .to_string()
                        })
                } else {
                    format!(
                        "{} · {}",
                        words.get("Local", "本地"),
                        target
                            .profile()
                            .or(target.shell())
                            .unwrap_or(words.get("Default shell", "默认终端"))
                    )
                };
                let mut row = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .min_w_0()
                    .gap(self.metrics.scale(spacing::TIGHT))
                    .py(self.metrics.scale(spacing::HALF))
                    .when(active == Some(id), |row| {
                        row.child(self.note("●").text_color(theme::swatch(palette::ACCENT)))
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("target.{id}")))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .tooltip(components::tooltip(label.clone()))
                            .child(components::line_text(label)),
                    );
                if let Page::Preview(index) = self.page
                    && !self.source.known(pane.target())
                {
                    row = row.child(self.button(
                        format!("templates.choose.{id}"),
                        words.get("Choose host", "选择主机"),
                        Variant::Ghost,
                        cx,
                        move |this, window, cx| this.navigate(Page::Choose(index, id), window, cx),
                    ));
                }
                row
            }
        }
    }

    fn choose(&self, index: usize, pane: PaneId, mut body: Div, cx: &mut Context<Self>) -> Div {
        let mut records = self.source.labels.values().collect::<Vec<_>>();
        records.sort_by_key(|(_, name)| name);
        if records.is_empty() {
            return body.child(self.note(self.words.get("No saved hosts.", "暂无已保存的主机。")));
        }
        for (i, (target, label)) in records.into_iter().enumerate() {
            let target = target.clone();
            body = body.child(
                self.row()
                    .child(self.label(label.clone()))
                    .child(self.button(
                        format!("templates.assign.{i}"),
                        self.words.get("Use once", "仅本次使用"),
                        Variant::Ghost,
                        cx,
                        move |this, window, cx| {
                            this.replacements.insert(pane, target.clone());
                            this.navigate(Page::Preview(index), window, cx);
                        },
                    )),
            );
        }
        body
    }
}

impl Render for Manager {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.metrics;
        let words = self.words;
        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::SNUG))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(metrics.title_size())
                    .child(words.title()),
            );
        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT));
        let mut footer = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(metrics.scale(spacing::TIGHT))
            .child(self.button(
                "templates.back",
                if self.page == Page::List {
                    words.get("Close", "关闭")
                } else {
                    words.get("Back", "返回")
                },
                Variant::Ghost,
                cx,
                |this, window, cx| this.back(window, cx),
            ));
        match self.page {
            Page::List => {
                body = body.child(self.note(words.get(
                    "Templates are saved on this device. Open a layout and choose which panes to connect.",
                    "模板仅保存在本机。打开布局后，可选择要连接的窗格。",
                )));
                body = self.list(body, cx);
                if self.source.layout.is_some() {
                    footer = footer.child(self.button(
                        "templates.new",
                        words.get("Save current layout", "保存当前布局"),
                        Variant::Primary,
                        cx,
                        |this, window, cx| this.navigate(Page::Save, window, cx),
                    ));
                } else {
                    body = body.child(self.note(words.get(
                        "Open a tab before saving this window.",
                        "请先在来源窗口打开一个标签，再保存布局。",
                    )));
                }
            }
            Page::Save | Page::Rename(_) => {
                header = header.child(self.note(if self.page == Page::Save {
                    words.get("Save current layout", "保存当前布局")
                } else {
                    words.get("Rename", "重命名")
                }));
                body = body.child(
                    div()
                        .flex_none()
                        .debug_selector(|| "templates.name".to_owned())
                        .child(self.name.clone()),
                );
                let empty_slots = self.page == Page::Save && !self.source.temporary.is_empty();
                if let Page::Save = self.page
                    && let Some(layout) = &self.source.layout
                {
                    if empty_slots {
                        body = body.child(
                            self.note(words.get(
                                "These connections are unavailable. Save empty slots or go back.",
                                "以下连接无法复用。可保留空位保存，或返回取消。",
                            ))
                            .debug_selector(|| "templates.omitted".to_string())
                            .text_color(theme::swatch(palette::WARNING)),
                        );
                        for omitted in &self.source.temporary {
                            body = body.child(self.note(omitted.clone()));
                        }
                    }
                    body = self.preview(layout, body, cx);
                }
                footer = footer.child(self.button(
                    "templates.save",
                    if empty_slots {
                        words.get("Save with empty slots", "保留空位并保存")
                    } else {
                        words.get("Save", "保存")
                    },
                    Variant::Primary,
                    cx,
                    |this, _, cx| this.persist(this.name.read(cx).text().to_owned(), cx),
                ));
            }
            Page::Preview(index) => {
                let entry = &self.library.entries()[index];
                header = header.child(self.label(entry.name.clone()));
                body = body.child(self.note(words.get(
                    "Opens in a new window. No connection or command starts automatically.",
                    "将在新窗口打开。不会自动连接或执行命令。",
                )));
                body = self.preview(&entry.layout, body, cx);
                footer = footer
                    .child(self.button(
                        "templates.rename",
                        words.get("Rename", "重命名"),
                        Variant::Ghost,
                        cx,
                        move |this, window, cx| this.navigate(Page::Rename(index), window, cx),
                    ))
                    .child(self.button(
                        "templates.delete",
                        words.get("Delete", "删除"),
                        Variant::Ghost,
                        cx,
                        move |this, window, cx| this.navigate(Page::Delete(index), window, cx),
                    ))
                    .child(self.button(
                        "templates.open",
                        words.get("Open in new window", "在新窗口打开"),
                        Variant::Primary,
                        cx,
                        move |this, window, cx| match this.open(index, cx) {
                            Ok(()) => window.remove_window(),
                            Err(err) => {
                                this.error = Some(err);
                                cx.notify();
                            }
                        },
                    ));
            }
            Page::Choose(index, pane) => {
                body = body.child(self.note(words.get(
                    "Choose a host for this window only.",
                    "选择本次打开时要使用的主机。",
                )));
                body = self.choose(index, pane, body, cx);
            }
            Page::Delete(index) => {
                body = body
                    .child(
                        self.row()
                            .child(self.label(self.library.entries()[index].name.clone())),
                    )
                    .child(self.note(words.get(
                        "Delete this template? Open sessions will stay connected.",
                        "删除此模板？已打开的会话将保持连接。",
                    )));
                footer = footer.child(self.button(
                    "templates.confirm-delete",
                    words.get("Delete", "删除"),
                    Variant::Danger,
                    cx,
                    |this, _, cx| this.persist(String::new(), cx),
                ));
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::SNUG))
            .p(metrics.scale(spacing::SNUG))
            .bg(theme::swatch(palette::CANVAS))
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .text_size(metrics.body_size())
            .id("templates")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.back(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .child(
                div()
                    .id("templates.content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .when_some(self.error.clone(), |column, error| {
                column.child(
                    self.note(error)
                        .text_color(theme::swatch(palette::DANGER))
                        .debug_selector(|| "templates.error".to_string()),
                )
            })
            .when(self.writing, |column| {
                column.child(self.note(words.get("Saving…", "正在保存…")))
            })
            .child(footer)
    }
}
