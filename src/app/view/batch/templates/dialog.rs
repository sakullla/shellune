//! Template browser, ordered step editor, and final parameter preview.
use super::*;
use Action::*;
use Variant::{Danger, Ghost, Primary};

const TEMPLATE_CONCURRENCY_WIDTH: f32 = 80.0;

fn row(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_wrap()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT))
}

fn command_text(text: String, m: Metrics) -> Div {
    div()
        .p(m.scale(spacing::TIGHT))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(palette::SURFACE_SUNKEN))
        .whitespace_normal()
        .font_family(crate::app::terminal::monospace_family())
        .text_size(m.caption_size())
        .child(text)
}

impl Browser {
    pub(in crate::app::view) fn handles(&self) -> impl Iterator<Item = FocusHandle> {
        self.stops
            .borrow()
            .iter()
            .filter_map(|s| match &s.kind {
                StopKind::Field(handle) => Some(handle.clone()),
                StopKind::Action(_) => None,
            })
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub(in crate::app::view) fn owns_focus(&self, handle: &FocusHandle) -> bool {
        self.stops
            .borrow()
            .iter()
            .any(|s| matches!(&s.kind,StopKind::Field(f) if f==handle))
    }

    fn register(&self, kind: StopKind) -> ScrollAnchor {
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        self.stops.borrow_mut().push(Stop {
            kind,
            anchor: anchor.clone(),
        });
        anchor
    }

    fn input(&self, id: impl Into<String>, field: &Field, cx: &App) -> Stateful<Div> {
        let id = id.into();
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .anchor_scroll(Some(
                self.register(StopKind::Field(field.read(cx).focus_handle().clone())),
            ))
            .flex_none()
            .min_w_0()
            .child(field.clone())
    }

    fn button(
        &self,
        id: impl Into<String>,
        label: &'static str,
        action: Action,
        variant: Variant,
        m: Metrics,
        cx: &mut Context<ShelluneView>,
    ) -> Stateful<Div> {
        let button = self.face(label, action, variant, m);
        self.command(button, id.into(), action, cx)
    }

    /// [`Self::button`] as an answer in the dialog's foot.
    fn foot_button(
        &self,
        id: impl Into<String>,
        label: &'static str,
        action: Action,
        variant: Variant,
        m: Metrics,
        cx: &mut Context<ShelluneView>,
    ) -> Stateful<Div> {
        components::dialog_action(self.button(id, label, action, variant, m, cx), m)
    }

    /// A choice that stays on, marked the way every other one is.
    fn toggle(
        &self,
        id: impl Into<String>,
        label: &'static str,
        action: Action,
        on: bool,
        m: Metrics,
        cx: &mut Context<ShelluneView>,
    ) -> Stateful<Div> {
        let button = components::marked_choice(self.face(label, action, Ghost, m), on, m);
        self.command(button, id.into(), action, cx)
    }

    fn face(&self, label: &'static str, action: Action, variant: Variant, m: Metrics) -> Div {
        if self.focused == Some(action) {
            components::compact_button_with_state(label, variant, ControlState::Focused, m)
        } else {
            components::compact_button(label, variant, m)
        }
    }

    fn command(
        &self,
        button: Div,
        id: String,
        action: Action,
        cx: &mut Context<ShelluneView>,
    ) -> Stateful<Div> {
        button
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .anchor_scroll(Some(self.register(StopKind::Action(action))))
            .on_click(cx.listener(move |view, _, _, cx| view.template_action(action, cx)))
    }
}

impl ShelluneView {
    pub(in crate::app::view::batch) fn template_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(b) = self.batch.template_browser.as_mut() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if key == "escape" {
            self.back_from_template(cx);
            return true;
        }
        let stops = b.stops.borrow();
        let current = stops
            .iter()
            .position(|s| matches!(&s.kind,StopKind::Field(f) if f.is_focused(window)));
        let selected = stops
            .iter()
            .position(|s| matches!(s.kind,StopKind::Action(a) if Some(a)==b.focused));
        let in_search = b.query.read(cx).focus_handle().is_focused(window);
        let marked = current.or(selected);
        if key == "tab" && !stops.is_empty() {
            let next = match marked {
                Some(i) => menu::step(i, if mods.shift { -1 } else { 1 }, stops.len()),
                None if mods.shift => stops.len() - 1,
                None => 0,
            };
            let stop = &stops[next];
            b.focused = None;
            match &stop.kind {
                StopKind::Action(a) => {
                    b.focused = Some(*a);
                    window.focus(&self.root_focus);
                }
                StopKind::Field(f) => window.focus(f),
            }
            let anchor = stop.anchor.clone();
            window.on_next_frame(move |window, cx| anchor.scroll_to(window, cx));
            cx.notify();
            return true;
        }
        if in_search && matches!(key, "up" | "down" | "enter") {
            let matches: Vec<_> = stops
                .iter()
                .filter_map(|s| match s.kind {
                    StopKind::Action(a @ Select(_)) => Some((a, &s.anchor)),
                    _ => None,
                })
                .collect();
            if matches.is_empty() {
                return true;
            }
            let at = matches
                .iter()
                .position(|(a, _)| Some(*a) == b.focused)
                .unwrap_or(0);
            if key == "enter" {
                let action = matches[at].0;
                drop(stops);
                self.template_action(action, cx);
            } else {
                let next = menu::step(at, if key == "down" { 1 } else { -1 }, matches.len());
                b.focused = Some(matches[next].0);
                let anchor = matches[next].1.clone();
                window.on_next_frame(move |window, cx| anchor.scroll_to(window, cx));
                cx.notify();
            }
            return true;
        }
        if current.is_none() && matches!(key, "space" | "enter") {
            if let Some(index) = selected
                && let StopKind::Action(a) = stops[index].kind
            {
                drop(stops);
                self.template_action(a, cx);
            }
            return true;
        }
        current.is_none()
    }

    pub(in crate::app::view::batch) fn template_dialog(
        &self,
        b: &Browser,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        b.stops.borrow_mut().clear();
        let m = self.metrics();
        let l = |a, b| self.batch_label(a, b);
        let title = if b.editor.is_some() {
            l("Edit task template", "编辑任务模板")
        } else if b.preview.as_ref().is_some_and(|p| p.deleting) {
            l("Delete template?", "删除模板？")
        } else if b.preview.is_some() {
            l("Preview task template", "预览任务模板")
        } else if b.origin.is_draft() {
            l("Manage task templates", "管理任务模板")
        } else {
            l("New task", "新建任务")
        };
        let (header, subtitle) = self.modal_header(
            title.to_owned(),
            None,
            "batch.templates.close",
            cx,
            |view, cx| view.back_from_template(cx),
        );
        let mut body = div()
            .flex()
            .flex_none()
            .flex_col()
            .min_w_0()
            .text_size(m.label_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .px(m.space(spacing::LOOSE))
            .pb(m.space(spacing::LOOSE))
            .gap(m.scale(spacing::SNUG));
        let mut footer = components::modal_footer(m);
        if let Some(editor) = &b.editor {
            body = self.template_editor_body(b, editor, body, cx);
            footer = footer
                .child(b.foot_button(
                    "batch.templates.back",
                    l("Cancel", "取消"),
                    Back,
                    Variant::Soft,
                    m,
                    cx,
                ))
                .child(b.foot_button(
                    "batch.templates.save",
                    l("Save template", "保存模板"),
                    Save,
                    Primary,
                    m,
                    cx,
                ));
        } else if let Some(p) = &b.preview {
            let entry = &b.entries[p.index];
            body = body
                .child(components::section_label(self.template_group(p.index), m))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_normal()
                        .child(entry.name.clone()),
                );
            if p.deleting {
                body = body.child(components::form_hint(
                    l(
                        "Tasks, drafts and run history are kept.",
                        "已保存任务、草稿及运行历史将保留。",
                    ),
                    m,
                ));
                footer = footer
                    .child(b.foot_button(
                        "batch.templates.back",
                        l("Keep", "保留"),
                        Back,
                        Variant::Soft,
                        m,
                        cx,
                    ))
                    .child(b.foot_button(
                        "batch.templates.delete.yes",
                        l("Delete", "删除"),
                        ConfirmDelete,
                        Variant::Destructive,
                        m,
                        cx,
                    ));
            } else {
                body = self.template_preview_body(b, p, entry, body, cx);
                footer = footer.child(b.foot_button(
                    "batch.templates.back",
                    l("Back", "返回"),
                    Back,
                    Variant::Soft,
                    m,
                    cx,
                ));
                let label = if b.origin.is_draft() {
                    l("Replace steps & settings", "确认替换步骤与策略")
                } else {
                    l("Create draft", "创建草稿")
                };
                footer = footer.child(b.foot_button(
                    "batch.templates.apply",
                    label,
                    Apply,
                    Primary,
                    m,
                    cx,
                ));
            }
        } else {
            body = self.template_list_body(b, body, cx);
            footer = footer.child(b.foot_button(
                "batch.templates.back",
                l("Back", "返回"),
                Back,
                Variant::Soft,
                m,
                cx,
            ));
            if b.origin.is_draft() {
                footer = footer.child(b.foot_button(
                    "batch.templates.from_draft",
                    l("Save draft as template", "将草稿另存为模板"),
                    FromDraft,
                    Variant::Soft,
                    m,
                    cx,
                ));
            } else {
                footer = footer.child(b.foot_button(
                    "batch.templates.blank",
                    l("Blank task", "空白任务"),
                    Blank,
                    Primary,
                    m,
                    cx,
                ));
            }
        }
        if let Some(error) = &b.error {
            footer = div()
                .flex()
                .flex_col()
                .child(
                    components::banner(Tone::Danger, m)
                        .text_size(m.caption_size())
                        .debug_selector(|| "batch.templates.error".into())
                        .child(error.clone()),
                )
                .child(footer);
        }
        self.modal_with(
            window,
            "batch.templates.dialog",
            860.,
            ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            components::ModalBehaviour {
                scroll: Some(b.scroll.clone()),
                ..Default::default()
            },
        )
    }

    fn template_list_body(&self, b: &Browser, mut body: Div, cx: &mut Context<Self>) -> Div {
        let l = |a, b| self.batch_label(a, b);
        let m = self.metrics();
        let query = b.query.read(cx).text().trim().to_lowercase();
        body = body
            .child(b.input("batch.templates.search", &b.query, cx))
            .child(
                row(m)
                    .child(components::section_label(
                        l("Manage templates", "管理模板"),
                        m,
                    ))
                    .child(b.button(
                        "batch.templates.create",
                        l("New template", "新建模板"),
                        Create,
                        Ghost,
                        m,
                        cx,
                    ))
                    .child(b.button(
                        "batch.templates.reload",
                        l("Reload", "重新加载"),
                        Reload,
                        Ghost,
                        m,
                        cx,
                    ))
                    .when(!query.is_empty(), |r| {
                        r.child(b.button(
                            "batch.templates.clear",
                            l("Clear search", "清空搜索"),
                            Clear,
                            Ghost,
                            m,
                            cx,
                        ))
                    }),
            );
        if let Some(message) = b.notice {
            body = body.child(
                components::form_hint(message, m)
                    .debug_selector(|| "batch.templates.notice".into()),
            );
        }
        let mut shown = 0;
        for (start, end) in [(0, BUILTIN_COUNT), (BUILTIN_COUNT, b.entries.len())] {
            body = body.child(components::section_label(self.template_group(start), m));
            if start == end && query.is_empty() {
                body = body.child(components::form_hint(
                    l(
                        "Create a template or copy a built-in one.",
                        "可新建模板，也可复制内置模板后修改。",
                    ),
                    m,
                ));
            }
            for i in start..end {
                let entry = &b.entries[i];
                if !entry.name.to_lowercase().contains(&query)
                    && !entry.description.to_lowercase().contains(&query)
                {
                    continue;
                }
                let selected = b.focused == Some(Select(i)) || (b.focused.is_none() && shown == 0);
                shown += 1;
                let id = format!("batch.templates.row.{i}");
                let mut meta = copy::fill_count(copy::ux().batch_count_steps, entry.steps.len());
                if !entry.description.is_empty() {
                    meta.push_str(" · ");
                    meta.push_str(&entry.description);
                }
                body = body.child(
                    components::list_row_frame(
                        if selected {
                            components::ControlState::Selected
                        } else {
                            components::ControlState::Resting
                        },
                        m,
                    )
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .anchor_scroll(Some(b.register(StopKind::Action(Select(i)))))
                    .cursor_pointer()
                    .flex_col()
                    .items_start()
                    .gap(m.space(spacing::HALF))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(entry.name.clone()),
                    )
                    .child(components::form_hint(meta, m))
                    .on_click(
                        cx.listener(move |view, _, _, cx| view.template_action(Select(i), cx)),
                    ),
                );
            }
        }
        if shown == 0 {
            body = body.child(components::form_hint(
                l("No matching templates", "没有匹配的模板"),
                m,
            ));
        }
        body
    }

    fn template_preview_body(
        &self,
        b: &Browser,
        p: &Preview,
        entry: &BatchTemplate,
        mut body: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let m = self.metrics();
        let l = |a, b| self.batch_label(a, b);
        if !entry.description.is_empty() {
            body = body.child(components::form_hint(entry.description.clone(), m));
        }
        let mut manage = row(m).child(b.button(
            "batch.templates.copy",
            l("Copy & edit", "复制并修改"),
            Copy,
            Ghost,
            m,
            cx,
        ));
        if p.index >= BUILTIN_COUNT {
            manage = manage
                .child(b.button(
                    "batch.templates.edit",
                    l("Edit", "编辑"),
                    Edit,
                    Ghost,
                    m,
                    cx,
                ))
                .child(b.button(
                    "batch.templates.delete",
                    l("Delete", "删除"),
                    Delete,
                    Ghost,
                    m,
                    cx,
                ));
        }
        body = body.child(manage);
        if b.origin.is_draft() {
            body = body.child(components::form_hint(
                format!(
                    "{} · {} · {}",
                    l(
                        "Replaces current steps and settings. Keeps task name and explicit targets",
                        "将替换现有步骤与策略，保留任务名称和明确选择的主机"
                    ),
                    copy::fill_count(copy::ux().batch_count_steps, self.batch.steps().len()),
                    self.policy_name(self.batch.on_failure())
                ),
                m,
            ));
        } else if self.batch.has_command_draft(cx) {
            body = body.child(components::form_hint(
                l(
                    "A new draft replaces your current editor contents.",
                    "新建草稿将替换当前正在编辑的内容。",
                ),
                m,
            ));
        }
        if self.batch.has_command_draft(cx) {
            let concurrency = self.batch.concurrency().map_or("", |f| f.read(cx).text());
            body = body.child(components::section_label(
                format!(
                    "{} · {} {} · {}",
                    l("Current steps", "当前步骤"),
                    l("Concurrency", "并发"),
                    concurrency,
                    self.policy_name(self.batch.on_failure())
                ),
                m,
            ));
            for (i, field) in self.batch.steps().iter().enumerate() {
                let text = self.batch.operation(i).map_or_else(
                    || field.read(cx).text().to_owned(),
                    |op| self.operation_name(op).to_owned(),
                );
                body = body.child(components::form_hint(format!("{:02}   {text}", i + 1), m));
            }
            body = body.child(components::section_label(l("New steps", "替换为"), m));
        }
        let targets: Vec<_> = if b.origin.is_draft() {
            self.batch.template_targets().collect()
        } else {
            Vec::new()
        };
        body = body.child(div().child(format!(
            "{} {}  ·  {} {}  ·  {}",
            l("Selected hosts", "已选主机"),
            targets.len(),
            l("Concurrency", "并发"),
            entry.concurrency,
            self.policy_name(entry.on_failure)
        )));
        for target in targets {
            body = body.child(components::form_hint(
                format!("{}  ·  {}", target.label(), target.destination()),
                m,
            ));
        }
        if !p.fields.is_empty() {
            let hint = l(
                "Values apply literally to all hosts, without shell escaping. Expanded commands can appear in tasks and history. Do not enter passwords.",
                "对所有主机按原文替换，不自动转义。展开后的命令可能写入任务和运行历史，请勿填写密码。",
            );
            body = body.child(components::form_hint(hint, m));
            for (i, (name, f)) in p.fields.iter().enumerate() {
                body = body
                    .child(components::section_label(name.clone(), m))
                    .child(b.input(format!("batch.templates.value.{i}"), f, cx));
            }
        }
        if entry
            .steps
            .iter()
            .any(|s| matches!(s, Step::Maintenance(_)))
        {
            body = body.child(self.commands_button(b, cx));
        }
        let expanded = match p.expand(entry, cx) {
            Ok(steps) => Some(steps),
            Err(err) => {
                body = body.child(components::form_hint(self.definition_error(err), m));
                None
            }
        };
        for (i, step) in entry.steps.iter().enumerate() {
            let (label, command) = match step {
                Step::Command { text, .. } => (
                    l("Command", "命令"),
                    Some(
                        expanded
                            .as_ref()
                            .map_or(text.as_str(), |steps| steps[i].command())
                            .to_owned(),
                    ),
                ),
                Step::Maintenance(op) => {
                    (self.operation_name(*op), b.expanded.then(|| op.command()))
                }
            };
            body = body.child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("{:02}   {label}", i + 1)),
            );
            if let Some(command) = command {
                body = body.child(
                    command_text(command, m)
                        .debug_selector(move || format!("batch.templates.preview.{i}")),
                );
            }
        }
        body
    }

    fn policy_name(&self, policy: FailurePolicy) -> &'static str {
        match policy {
            FailurePolicy::SkipHost => copy::ux().batch_failure_skip,
            FailurePolicy::StopAfterFailure => copy::ux().batch_failure_stop,
        }
    }

    fn commands_button(&self, b: &Browser, cx: &mut Context<Self>) -> Stateful<Div> {
        b.button(
            "batch.templates.commands",
            if b.expanded {
                self.batch_label("Hide built-in commands", "收起内置命令")
            } else {
                self.batch_label("Show built-in commands", "查看内置命令")
            },
            ToggleCommands,
            Ghost,
            self.metrics(),
            cx,
        )
    }

    fn template_editor_body(
        &self,
        b: &Browser,
        ed: &Editor,
        mut body: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let m = self.metrics();
        let l = |a, b| self.batch_label(a, b);
        body = body
            .child(components::form_hint(
                l(
                    "Saved as local text. Check commands and defaults for addresses or secrets.",
                    "以明文保存在本机，请检查命令和默认值中的固定地址与敏感信息。",
                ),
                m,
            ))
            .child(components::section_label(l("Name", "名称"), m))
            .child(b.input("batch.templates.name", &ed.name, cx))
            .child(components::section_label(
                l("Description (optional)", "说明（可选）"),
                m,
            ))
            .child(b.input("batch.templates.description", &ed.description, cx));
        let mut policy = row(m)
            .child(components::section_label(l("Concurrency", "并发"), m))
            .child(
                b.input("batch.templates.concurrency", &ed.concurrency, cx)
                    .w(m.scale(TEMPLATE_CONCURRENCY_WIDTH)),
            );
        for failure in FailurePolicy::ALL {
            let id = match failure {
                FailurePolicy::SkipHost => "skip",
                FailurePolicy::StopAfterFailure => "stop",
            };
            policy = policy.child(b.button(
                format!("batch.templates.policy.{id}"),
                self.policy_name(failure),
                Policy(failure),
                if failure == ed.on_failure {
                    Primary
                } else {
                    Ghost
                },
                m,
                cx,
            ));
        }
        body=body.child(policy).child(components::form_hint(l(
            "Enable parameters on individual commands with {{name}} or {{name:default}}. Shift+Enter adds a new line.",
            "在命令步骤中启用参数后可使用 {{name}} 或 {{name:default}}。Shift+Enter 换行。"),m));
        if ed.steps.iter().any(|s| matches!(s, Line::Operation(_))) {
            body = body.child(self.commands_button(b, cx));
        }
        for (i, line) in ed.steps.iter().enumerate() {
            let mut controls = row(m).child(div().font_weight(FontWeight::MEDIUM).child(format!(
                "{:02}   {}",
                i + 1,
                match line {
                    Line::Command(..) => l("Command", "命令"),
                    Line::Operation(op) => self.operation_name(*op),
                }
            )));
            if i > 0 {
                controls = controls.child(b.button(
                    format!("batch.templates.up.{i}"),
                    l("Up", "上移"),
                    Move(i, i - 1),
                    Ghost,
                    m,
                    cx,
                ));
            }
            if i + 1 < ed.steps.len() {
                controls = controls.child(b.button(
                    format!("batch.templates.down.{i}"),
                    l("Down", "下移"),
                    Move(i, i + 1),
                    Ghost,
                    m,
                    cx,
                ));
            }
            controls = controls.child(b.button(
                format!("batch.templates.remove.{i}"),
                l("Remove", "移除"),
                Remove(i),
                Ghost,
                m,
                cx,
            ));
            match line {
                Line::Command(f, on) => {
                    body = body
                        .child(controls.child(b.toggle(
                            format!("batch.templates.parameters.{i}"),
                            if *on {
                                l("Parameters on", "参数已开启")
                            } else {
                                l("Enable parameters", "启用参数")
                            },
                            ToggleParameters(i),
                            *on,
                            m,
                            cx,
                        )))
                        .child(b.input(format!("batch.templates.command.{i}"), f, cx));
                }
                Line::Operation(op) => {
                    body = body.child(controls.child(b.button(
                        format!("batch.templates.convert.{i}"),
                        l("Convert to text", "转为普通命令"),
                        Convert(i),
                        Ghost,
                        m,
                        cx,
                    )));
                    if ed.converting == Some(i) {
                        body = body
                            .child(components::form_hint(
                                l(
                                    "This removes special handling, including reboot verification.",
                                    "转换会失去重启验证等专用行为。",
                                ),
                                m,
                            ))
                            .child(
                                row(m)
                                    .child(b.button(
                                        "batch.templates.convert.cancel",
                                        l("Cancel", "取消"),
                                        Back,
                                        Ghost,
                                        m,
                                        cx,
                                    ))
                                    .child(b.button(
                                        "batch.templates.convert.yes",
                                        l("Convert", "确认转换"),
                                        ConfirmConvert(i),
                                        Danger,
                                        m,
                                        cx,
                                    )),
                            );
                    }
                    if b.expanded {
                        body = body.child(command_text(op.command(), m));
                    }
                }
            }
        }
        let mut additions = row(m).child(b.button(
            "batch.templates.add",
            l("Add command", "添加命令"),
            Add(None),
            Ghost,
            m,
            cx,
        ));
        for (i, op) in [
            Op::Inspect,
            Op::Preview,
            Op::Upgrade,
            Op::RebootIfNeeded,
            Op::Reboot,
            Op::Verify,
        ]
        .into_iter()
        .enumerate()
        {
            additions = additions.child(b.button(
                format!("batch.templates.add.{i}"),
                self.operation_name(op),
                Add(Some(op)),
                Ghost,
                m,
                cx,
            ));
        }
        body.child(components::section_label(
            l("Append a step", "在末尾添加步骤"),
            m,
        ))
        .child(additions)
    }
}
