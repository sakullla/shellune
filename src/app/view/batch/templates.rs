//! Separate, target-free editing and preview. The live task is left untouched
//! until the user accepts a fully rendered, still-current template.
use super::*;
use crate::app::view::overlays::PaletteReturn;
use crate::app::{palette as menu, text_field::TextField};
use gpui::{App, Entity, FocusHandle, KeyDownEvent, ScrollAnchor, ScrollHandle};
use shellune_core::{
    BatchStep, MAX_BATCH_STEPS, MaintenanceStep as Op,
    batch_templates::{BatchTemplate, Problem, Step, TemplateId},
};
use shellune_storage::batch_templates::{Error, Library};
use std::{cell::RefCell, collections::HashMap};

mod dialog;

pub(super) const BUILTIN_COUNT: usize = 3;

enum Origin {
    New,
    Draft,
    Palette {
        search: PaletteReturn,
        opened_batch: bool,
    },
}

impl Origin {
    fn is_draft(&self) -> bool {
        matches!(self, Self::Draft)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    ToggleCommands,
    Back,
    Blank,
    Create,
    FromDraft,
    Reload,
    Clear,
    Select(usize),
    Apply,
    Edit,
    Copy,
    Delete,
    ConfirmDelete,
    Save,
    Add(Option<Op>),
    Remove(usize),
    Move(usize, usize),
    ToggleParameters(usize),
    Convert(usize),
    ConfirmConvert(usize),
    Policy(FailurePolicy),
}

enum StopKind {
    Action(Action),
    Field(FocusHandle),
}
struct Stop {
    kind: StopKind,
    anchor: ScrollAnchor,
}

type Field = Entity<TextField>;
enum Line {
    Command(Field, bool),
    Operation(Op),
}

struct Editor {
    original: Option<BatchTemplate>,
    name: Field,
    description: Field,
    steps: Vec<Line>,
    concurrency: Field,
    on_failure: FailurePolicy,
    converting: Option<usize>,
}

struct Preview {
    index: usize,
    fields: Vec<(String, Field)>,
    deleting: bool,
}

impl Preview {
    fn expand(&self, entry: &BatchTemplate, cx: &App) -> Result<Vec<BatchStep>, Problem> {
        let values: HashMap<_, _> = self
            .fields
            .iter()
            .map(|(k, f)| (k.clone(), f.read(cx).text().to_owned()))
            .collect();
        entry.expand(&values)
    }
}

pub(crate) struct Browser {
    origin: Origin,
    return_focus: FocusHandle,
    entries: Vec<BatchTemplate>,
    query: Field,
    preview: Option<Preview>,
    editor: Option<Editor>,
    error: Option<String>,
    notice: Option<&'static str>,
    expanded: bool,
    scroll: ScrollHandle,
    // Rebuilt in display order. Fields and actions share one tab ring, even
    // when rows move, filtering changes, or parameters appear.
    stops: RefCell<Vec<Stop>>,
    focused: Option<Action>,
}

#[cfg(test)]
impl Browser {
    pub(crate) fn editing_name<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        self.editor.as_ref().map(|ed| ed.name.read(cx).text())
    }
}

fn field(placeholder: &str, value: String, command: bool, cx: &mut Context<ShelluneView>) -> Field {
    let mut previous = value.clone();
    let f = cx.new(|cx| {
        let mut field = TextField::with_text(placeholder.to_owned(), value, cx);
        if command {
            field.set_keeps_line_breaks(true, cx);
        }
        field
    });
    cx.observe(&f, move |view, field, cx| {
        let text = field.read(cx).text();
        if text != previous {
            previous = text.to_owned();
            if let Some(b) = view.batch.template_browser.as_mut() {
                if field == b.query {
                    b.focused = None;
                    b.scroll = ScrollHandle::new();
                } else {
                    b.error = None;
                }
            }
            cx.notify();
        }
    })
    .detach();
    f
}

impl Editor {
    fn new(entry: BatchTemplate, editing: bool, cx: &mut Context<ShelluneView>) -> Self {
        let original = editing.then(|| entry.clone());
        let steps = entry
            .steps
            .into_iter()
            .map(|step| match step {
                Step::Command { text, parameters } => {
                    Line::Command(field("", text, true, cx), parameters)
                }
                Step::Maintenance(kind) => Line::Operation(kind),
            })
            .collect();
        Self {
            original,
            name: field("", entry.name, false, cx),
            description: field("", entry.description, false, cx),
            steps,
            concurrency: field("", entry.concurrency.to_string(), false, cx),
            on_failure: entry.on_failure,
            converting: None,
        }
    }

    fn definition(&self, cx: &App) -> Result<BatchTemplate, Problem> {
        let t = BatchTemplate {
            id: self.original.as_ref().map(|e| e.id).unwrap_or_default(),
            name: self.name.read(cx).text().trim().to_owned(),
            description: self.description.read(cx).text().trim().to_owned(),
            steps: self
                .steps
                .iter()
                .map(|line| match line {
                    Line::Command(f, parameters) => Step::Command {
                        text: f.read(cx).text().to_owned(),
                        parameters: *parameters,
                    },
                    Line::Operation(kind) => Step::Maintenance(*kind),
                })
                .collect(),
            concurrency: self
                .concurrency
                .read(cx)
                .text()
                .trim()
                .parse()
                .map_err(|_| Problem::Concurrency)?,
            on_failure: self.on_failure,
        };
        t.parameters()?;
        Ok(t)
    }
}

impl ShelluneView {
    fn definition_error(&self, error: Problem) -> String {
        if self.workspace.locale() != copy::Locale::Chinese {
            return error.to_string();
        }
        match error {
            Problem::Name => "请输入有效的模板名称，不能含控制字符。".into(),
            Problem::Steps => format!("请设置 1–{MAX_BATCH_STEPS} 个步骤。"),
            Problem::Concurrency => format!(
                "并发数须在 1–{} 之间。",
                shellune_core::MAX_BATCH_CONCURRENCY
            ),
            Problem::Command(i) => format!(
                "第 {i} 步命令不能为空，且最多 {} 个字符。",
                shellune_core::MAX_STEP_COMMAND_CHARS
            ),
            Problem::Syntax(i, line, col) => {
                format!("第 {i} 步第 {line} 行、第 {col} 列的参数格式有误。")
            }
            Problem::Conflict(i, name) => format!("第 {i} 步中 {name} 的默认值与之前的设置冲突。"),
            Problem::Missing(i, name) => format!("请填写第 {i} 步所需的参数 {name}。"),
        }
    }

    fn library_error(&self, error: Error) -> String {
        if self.workspace.locale() != copy::Locale::Chinese {
            return error.to_string();
        }
        match error {
            Error::Duplicate => "已有同名模板，请改名后再保存。".into(),
            Error::Changed => "模板已被修改或删除，请返回并重新加载。".into(),
            Error::Storage(reason) => format!("无法读写本机模板，原文件未覆盖。{reason}"),
        }
    }

    fn builtins(&self) -> Vec<BatchTemplate> {
        self.maintenance_presets()
            .into_iter()
            .map(|(_, name, ops)| BatchTemplate {
                id: TemplateId::default(),
                name: name.into(),
                description: ops
                    .iter()
                    .map(|op| self.operation_name(*op))
                    .collect::<Vec<_>>()
                    .join(" → "),
                steps: ops.iter().copied().map(Step::Maintenance).collect(),
                concurrency: 1,
                on_failure: FailurePolicy::StopAfterFailure,
            })
            .collect()
    }

    fn catalog(&self) -> (Vec<BatchTemplate>, Option<String>) {
        let mut entries = self.builtins();
        let error = match Library::load(self.store.root()) {
            Ok(lib) => {
                entries.extend_from_slice(lib.entries());
                None
            }
            Err(err) => Some(self.library_error(err)),
        };
        (entries, error)
    }

    pub(in crate::app::view) fn batch_palette_templates(&self) -> Vec<BatchTemplate> {
        if self.batch.template_browser.is_some()
            || self.batch.review.is_some()
            || self.batch.is_retry()
        {
            return Vec::new();
        }
        self.catalog().0
    }

    fn template_group(&self, i: usize) -> &'static str {
        if i < BUILTIN_COUNT {
            self.batch_label("Built-in templates", "内置模板")
        } else {
            self.batch_label("My templates · On this device", "我的模板 · 本机")
        }
    }

    pub(in crate::app::view) fn batch_template_entries(&self) -> Vec<menu::Entry> {
        let presets = self.maintenance_presets();
        self.batch
            .palette_templates
            .iter()
            .enumerate()
            .map(|(i, entry)| menu::Entry {
                command: menu::Command::PreviewBatchTemplate(match presets.get(i) {
                    Some(&(key, ..)) => menu::BatchTemplateKey::BuiltIn(key),
                    None => menu::BatchTemplateKey::Personal(entry.id),
                }),
                group: menu::Group::Actions,
                title: format!(
                    "{} · {}",
                    self.batch_label("Task template", "任务模板"),
                    entry.name
                ),
                detail: format!(
                    "{} · {} · {}",
                    self.template_group(i),
                    copy::fill_count(copy::ux().batch_count_steps, entry.steps.len()),
                    entry.description
                ),
                shortcut: None,
                icon: Icon::Layers,
                current: false,
            })
            .collect()
    }

    pub(in crate::app::view) fn preview_palette_template(
        &mut self,
        key: menu::BatchTemplateKey,
        search: PaletteReturn,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.batch.template_browser.is_some()
            || self.batch.review.is_some()
            || self.batch.is_retry()
        {
            return;
        }
        let index = match key {
            menu::BatchTemplateKey::BuiltIn(key) => self
                .maintenance_presets()
                .iter()
                .position(|preset| preset.0 == key),
            menu::BatchTemplateKey::Personal(id) => self
                .batch
                .palette_templates
                .iter()
                .enumerate()
                .skip(BUILTIN_COUNT)
                .find_map(|(i, entry)| (entry.id == id).then_some(i)),
        };
        let Some(index) = index else {
            return;
        };
        let opened_batch = !self.batch.view().is_open();
        if opened_batch {
            self.close_tools_for_modal(cx);
            self.close_editors_for_replacement(cx);
            self.open_batch_library(cx);
        }
        let origin = Origin::Palette {
            search,
            opened_batch,
        };
        let entries = std::mem::take(&mut self.batch.palette_templates);
        self.open_batch_template_browser(origin, entries, None, window, cx);
        self.template_action(Action::Select(index), cx);
    }

    pub(super) fn new_batch_from_templates(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (entries, error) = self.catalog();
        self.open_batch_template_browser(Origin::New, entries, error, window, cx);
    }

    pub(super) fn browse_batch_templates(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (entries, error) = self.catalog();
        self.open_batch_template_browser(Origin::Draft, entries, error, window, cx);
    }

    fn open_batch_template_browser(
        &mut self,
        origin: Origin,
        entries: Vec<BatchTemplate>,
        error: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let query = field(
            self.batch_label("Find by name or description", "搜索名称或说明"),
            String::new(),
            false,
            cx,
        );
        self.field_focus_pending = Some(query.read(cx).focus_handle().clone());
        self.batch.template_browser = Some(Browser {
            origin,
            return_focus: window
                .focused(cx)
                .filter(|f| self.is_overlay_internal_focus(f, cx))
                .unwrap_or_else(|| self.root_focus.clone()),
            entries,
            query,
            preview: None,
            editor: None,
            error,
            notice: None,
            expanded: false,
            scroll: ScrollHandle::new(),
            stops: RefCell::default(),
            focused: None,
        });
        cx.notify();
    }

    pub(super) fn back_from_template(&mut self, cx: &mut Context<Self>) {
        self.template_action(Action::Back, cx);
    }

    fn verify_entry(&self, i: usize, entry: &BatchTemplate) -> Result<(), String> {
        if i < BUILTIN_COUNT {
            return Ok(());
        }
        let library = Library::load(self.store.root()).map_err(|e| self.library_error(e))?;
        if library.entries().contains(entry) {
            Ok(())
        } else {
            Err(self.library_error(Error::Changed))
        }
    }

    fn draft_template(&self, cx: &App) -> Result<BatchTemplate, String> {
        Ok(BatchTemplate {
            id: TemplateId::default(),
            name: self
                .batch
                .name()
                .map_or_else(String::new, |f| f.read(cx).text().to_owned()),
            description: String::new(),
            steps: self
                .batch
                .steps()
                .iter()
                .enumerate()
                .map(|(i, f)| match self.batch.operation(i) {
                    Some(op) => Step::Maintenance(op),
                    None => Step::Command {
                        text: f.read(cx).text().to_owned(),
                        parameters: false,
                    },
                })
                .collect(),
            concurrency: self
                .batch
                .concurrency_value(cx)
                .map_err(|_| self.definition_error(Problem::Concurrency))?,
            on_failure: self.batch.on_failure(),
        })
    }

    fn template_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(mut b) = self.batch.template_browser.take() else {
            return;
        };
        b.focused = None;
        b.notice = None;
        if matches!(
            action,
            Action::Apply | Action::Back | Action::Save | Action::Remove(_) | Action::Blank
        ) {
            for handle in b.handles() {
                self.retire_focus_handle(&handle);
            }
        }
        match self.act_on_template(&mut b, action, cx) {
            Ok(false) => {}
            Ok(true) => self.batch.template_browser = Some(b),
            Err(message) => {
                b.error = Some(message);
                self.batch.template_browser = Some(b);
            }
        }
        cx.notify();
    }

    // Return false only when leaving the browser altogether.
    fn act_on_template(
        &mut self,
        b: &mut Browser,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        use Action::*;
        let mut focus = None;
        match action {
            ToggleCommands => b.expanded = !b.expanded,
            Back => {
                if let Some(ed) = b.editor.as_mut()
                    && ed.converting.take().is_some()
                {
                    return Ok(true);
                }
                if b.editor.take().is_some() {
                    b.error = None;
                } else if let Some(p) = b.preview.as_mut()
                    && p.deleting
                {
                    p.deleting = false;
                    b.error = None;
                } else if let Origin::Palette {
                    search,
                    opened_batch,
                } = &b.origin
                {
                    if *opened_batch {
                        self.dismiss_batch(cx);
                    }
                    self.resume_template_palette(search, cx);
                    return Ok(false);
                } else if b.preview.take().is_some() {
                    (b.entries, b.error) = self.catalog();
                } else {
                    self.field_focus_pending = Some(b.return_focus.clone());
                    return Ok(false);
                }
                focus = Some(b.preview.as_ref().map_or_else(
                    || b.query.read(cx).focus_handle().clone(),
                    |_| self.root_focus.clone(),
                ));
            }
            Blank => {
                self.open_batch_preview(cx);
                self.field_focus_pending = Some(self.root_focus.clone());
                return Ok(false);
            }
            Reload | Clear => {
                if action == Clear {
                    b.query.update(cx, |f, cx| f.set_text("", cx));
                }
                (b.entries, b.error) = self.catalog();
                focus = Some(b.query.read(cx).focus_handle().clone());
            }
            Select(index) => {
                let Some(entry) = b.entries.get(index) else {
                    return Ok(true);
                };
                self.verify_entry(index, entry)?;
                let vars = entry.parameters().map_err(|e| self.definition_error(e))?;
                let fields: Vec<_> = vars
                    .into_iter()
                    .map(|v| {
                        let input = field(&v.name, v.default.unwrap_or_default(), false, cx);
                        (v.name, input)
                    })
                    .collect();
                focus = Some(fields.first().map_or_else(
                    || self.root_focus.clone(),
                    |(_, f)| f.read(cx).focus_handle().clone(),
                ));
                b.preview = Some(Preview {
                    index,
                    fields,
                    deleting: false,
                });
                b.error = None;
            }
            Apply => {
                let Some(preview) = b.preview.as_ref() else {
                    return Ok(true);
                };
                let entry = &b.entries[preview.index];
                self.verify_entry(preview.index, entry)?;
                let steps = preview
                    .expand(entry, cx)
                    .map_err(|e| self.definition_error(e))?;
                if self.batch.is_retry() && b.origin.is_draft() {
                    return Err(copy::ux().batch_retry_note.into());
                }
                if !b.origin.is_draft() {
                    let task_name = self
                        .batch
                        .name()
                        .map(|f| f.read(cx).text().to_owned())
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| entry.name.clone());
                    self.open_batch_preview(cx);
                    self.batch.clear_targets();
                    if let Some(name) = self.batch.name() {
                        name.update(cx, |f, cx| f.set_text(task_name, cx));
                    }
                }
                self.batch
                    .apply_template(&steps, entry.concurrency, entry.on_failure, cx);
                self.reset_target_browser(cx);
                self.batch_targets_expanded = self.batch.target_count() == 0;
                self.field_focus_pending = Some(self.root_focus.clone());
                return Ok(false);
            }
            Create | FromDraft | Copy | Edit => {
                let entry = match action {
                    Create => BatchTemplate {
                        id: TemplateId::default(),
                        name: String::new(),
                        description: String::new(),
                        steps: vec![Step::Command {
                            text: String::new(),
                            parameters: false,
                        }],
                        concurrency: shellune_core::DEFAULT_BATCH_CONCURRENCY,
                        on_failure: FailurePolicy::default(),
                    },
                    FromDraft => self.draft_template(cx)?,
                    _ => {
                        let Some(p) = b.preview.as_ref() else {
                            return Ok(true);
                        };
                        if action == Edit && p.index < BUILTIN_COUNT {
                            return Ok(true);
                        }
                        let mut t = b.entries[p.index].clone();
                        self.verify_entry(p.index, &t)?;
                        if action == Copy {
                            t.id = TemplateId::default();
                            t.name.clear();
                        }
                        t
                    }
                };
                let editor = Editor::new(entry, action == Edit, cx);
                focus = Some(editor.name.read(cx).focus_handle().clone());
                b.editor = Some(editor);
                b.error = None;
            }
            Delete => {
                if let Some(p) = b.preview.as_mut()
                    && p.index >= BUILTIN_COUNT
                {
                    p.deleting = true;
                    focus = Some(self.root_focus.clone());
                }
            }
            Save | ConfirmDelete => {
                let library = if action == Save {
                    let Some(editor) = b.editor.as_ref() else {
                        return Ok(true);
                    };
                    let entry = editor
                        .definition(cx)
                        .map_err(|e| self.definition_error(e))?;
                    Library::update(self.store.root(), editor.original.as_ref(), Some(entry))
                } else {
                    let Some(p) = b
                        .preview
                        .as_ref()
                        .filter(|p| p.deleting && p.index >= BUILTIN_COUNT)
                    else {
                        return Ok(true);
                    };
                    Library::update(self.store.root(), Some(&b.entries[p.index]), None)
                }
                .map_err(|e| self.library_error(e))?;
                b.entries = self.builtins();
                b.entries.extend_from_slice(library.entries());
                b.editor = None;
                b.preview = None;
                b.error = None;
                b.query.update(cx, |f, cx| f.set_text("", cx));
                focus = Some(b.query.read(cx).focus_handle().clone());
                b.notice = Some(if action == Save {
                    self.batch_label("Template saved on this device", "模板已保存在本机")
                } else {
                    self.batch_label("Template deleted", "模板已删除")
                });
            }
            _ => {
                let Some(editor) = b.editor.as_mut() else {
                    return Ok(true);
                };
                editor
                    .update(action, cx)
                    .map_err(|e| self.definition_error(e))?;
                b.error = None;
            }
        }
        if let Some(handle) = focus {
            self.field_focus_pending = Some(handle);
            b.expanded = false;
            b.scroll = ScrollHandle::new();
        }
        Ok(true)
    }
}

impl Editor {
    fn update(&mut self, action: Action, cx: &mut Context<ShelluneView>) -> Result<(), Problem> {
        use Action::*;
        if !matches!(action, ConfirmConvert(_)) {
            self.converting = None;
        }
        match action {
            Add(kind) => {
                if self.steps.len() >= MAX_BATCH_STEPS {
                    return Err(Problem::Steps);
                }
                self.steps.push(kind.map_or_else(
                    || Line::Command(field("", String::new(), true, cx), false),
                    Line::Operation,
                ));
            }
            Remove(i) if i < self.steps.len() => {
                self.steps.remove(i);
            }
            Move(i, j) if i < self.steps.len() && j < self.steps.len() => self.steps.swap(i, j),
            ToggleParameters(i) => {
                if let Some(Line::Command(_, enabled)) = self.steps.get_mut(i) {
                    *enabled = !*enabled;
                }
            }
            Convert(i) => self.converting = Some(i),
            ConfirmConvert(i) if self.converting == Some(i) => {
                if let Some(Line::Operation(op)) = self.steps.get(i) {
                    self.steps[i] = Line::Command(field("", op.command(), true, cx), false);
                }
                self.converting = None;
            }
            Policy(policy) => self.on_failure = policy,
            _ => {}
        }
        Ok(())
    }
}
