//! A table can be read outside the transcript or runbook without reflowing it.
//! Both scroll axes and the selection belong to this reading session.
use super::*;
use crate::app::markdown::{self, TableAction, TableHandler};
use shellune_core::MdBlock;

const READER_MAX_WIDTH: f32 = 1440.0;
const COPY: &str = "table.reader.copy";

pub(super) struct TableReader {
    table: MdBlock,
    width: f32,
    columns: Rc<[markdown::TableColumnWidth]>,
    _shortcuts: gpui::Subscription,
    pub(super) focus: FocusHandle,
    vertical: gpui::ScrollHandle,
    horizontal: gpui::ScrollHandle,
}

impl ShelluneView {
    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_table_reader(
        &mut self,
        answer: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let source = shellune_core::parse_markdown(answer)
            .into_iter()
            .rev()
            .find_map(|block| {
                if let MdBlock::Table { source, .. } = block {
                    Some(source)
                } else {
                    None
                }
            })
            .ok_or("no table in the captured reply")?;
        self.open_table_reader(&source, window, cx);
        Ok(())
    }

    pub(super) fn table_handler(cx: &Context<Self>) -> TableHandler {
        let view = cx.entity().downgrade();
        Rc::new(move |action, source, key, window, app| {
            let _ = view.update(app, |view, cx| match action {
                TableAction::Copy => view.copy_text_with_feedback(source.to_string(), key, cx),
                TableAction::Expand => view.open_table_reader(&source, window, cx),
            });
        })
    }

    fn open_table_reader(&mut self, source: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.table_reader.is_some() || self.selectable_surface_obstructed(cx) {
            return;
        }
        // Retain only this table. A reply might be pruned, a note reloaded or
        // a new message appended while the user is inspecting this snapshot.
        let mut blocks = shellune_core::parse_markdown(source);
        let Some(table) = blocks.pop() else {
            return;
        };
        let MdBlock::Table { headers, rows, .. } = &table else {
            return;
        };
        if !blocks.is_empty() {
            return;
        }
        // The snapshot never mutates. Size the dialog once, independently of
        // viewport clipping and of the original panel's horizontal position.
        let metrics = self.metrics();
        let columns = markdown::table_column_widths(headers, rows, headers.len(), metrics);
        let width = columns
            .iter()
            .map(|width| f32::from(width.natural))
            .sum::<f32>()
            / metrics.zoom().factor()
            + spacing::LOOSE * 2.0;
        self.remember_focus(window, cx);
        self.markdown_selection.clear();
        let focus = cx.focus_handle();
        window.focus(&focus);
        // Bound actions run before capture_key_down. Keep the shell's shortcuts
        // (including customized ones) off the covered session, while leaving
        // system shortcuts and navigation to the MCP approval banner available.
        let own = window.window_handle().window_id();
        let view = cx.entity().downgrade();
        let shortcuts = cx.intercept_keystrokes(move |event, window, app| {
            if window.window_handle().window_id() != own {
                return;
            }
            let top = view
                .read_with(app, |view, app| {
                    view.table_reader_on_top(app)
                        && view.mcp_focused_banner_stop_with_cx(window, app).is_none()
                })
                .unwrap_or(false);
            if !top {
                return;
            }
            let (bindings, _) = app
                .key_bindings()
                .borrow()
                .bindings_for_input(std::slice::from_ref(&event.keystroke), &event.context_stack);
            if bindings.iter().any(|binding| {
                binding.predicate().is_some()
                    && !binding.action().partial_eq(&McpApprovalFocus)
                    && !binding.action().partial_eq(&McpApprovalFocusPrev)
            }) {
                app.stop_propagation();
            }
        });
        self.table_reader = Some(TableReader {
            table,
            columns: columns.into(),
            width: width.clamp(components::MODAL_WIDTH_LG, READER_MAX_WIDTH),
            _shortcuts: shortcuts,
            focus,
            horizontal: gpui::ScrollHandle::new(),
            vertical: gpui::ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn table_reader_on_top(&self, cx: &gpui::App) -> bool {
        self.table_reader.is_some() && !self.dialog_over_pickers_open(cx) && self.palette.is_none()
    }

    pub(super) fn close_table_reader(&mut self, cx: &mut Context<Self>) {
        if self.table_reader.take().is_some() {
            self.markdown_selection.clear();
            self.restore_focus_pending = true;
            cx.notify();
        }
    }

    fn copy_reader_table(&mut self, cx: &mut Context<Self>) {
        if let Some(TableReader {
            table: MdBlock::Table { source, .. },
            ..
        }) = &self.table_reader
        {
            self.copy_text_with_feedback(source.to_string(), COPY, cx);
        }
    }

    pub(super) fn table_reader_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(reader) = &self.table_reader else {
            return false;
        };
        if self.dialog_over_pickers_open(cx) || self.palette.is_some() {
            return false;
        }
        let key = &event.keystroke;
        let mods = key.modifiers;
        let copy = if cfg!(target_os = "macos") {
            mods.platform
        } else {
            mods.control
        };
        if key.key == "c" && copy && !mods.alt && !mods.shift {
            if !event.is_held {
                if let Some(selected) = self.markdown_selection.selected_text() {
                    self.copy_text(selected, cx);
                } else {
                    self.copy_reader_table(cx);
                }
            }
            return true;
        }
        if key.key == "tab" && !mods.platform && !mods.control && !mods.alt {
            window.cycle_focus_within(&reader.focus, mods.shift);
            cx.notify();
            return true;
        }
        if mods.modified() {
            return false;
        }
        match key.key.as_str() {
            "escape" => self.close_table_reader(cx),
            // Focused buttons already activate on key-up. Handling Enter or
            // Space here as well would copy twice for a single press.
            "left" | "right" => {
                let handle = &reader.horizontal;
                let step = handle.bounds().size.width * 0.4;
                let offset = handle.offset();
                let x = if key.key == "left" {
                    offset.x + step
                } else {
                    offset.x - step
                };
                handle.set_offset(gpui::point(
                    x.clamp(-handle.max_offset().width, px(0.0)),
                    offset.y,
                ));
                cx.notify();
            }
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&reader.vertical, &key.key);
                cx.notify();
            }
            _ => {}
        }
        true
    }

    pub(super) fn table_reader_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let reader = self.table_reader.as_ref()?;
        let MdBlock::Table { rows, headers, .. } = &reader.table else {
            return None;
        };
        let locale = self.workspace.locale();
        let words = copy::shared_for(locale);
        let metrics = self.metrics();
        let copied = self.is_copied_feedback(COPY);
        let copy = components::tab_button(
            components::icon_label_button_sized(
                if copied { Icon::Check } else { Icon::Copy },
                if copied {
                    words.copied_short
                } else {
                    words.md_table_copy
                },
                Variant::Secondary,
                components::ButtonSize::Compact,
                metrics,
            )
            .id(COPY)
            .debug_selector(|| COPY.to_owned())
            .tooltip(components::tooltip(words.md_table_copy_tip))
            .on_click(cx.listener(|view, _, _, cx| view.copy_reader_table(cx))),
        );
        let title = format!(
            "{} · {}",
            words.md_table_title,
            markdown::table_size(rows.len(), headers.len(), locale)
        );
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::Grid),
            title,
            None,
            Some(copy.into_any_element()),
            "table.reader.close",
            cx,
            Self::close_table_reader,
        );
        let mut options = self.markdown_options("table.reader", cx);
        options.expanded_table = Some(markdown::ExpandedTable {
            columns: reader.columns.clone(),
            horizontal: reader.horizontal.clone(),
            vertical: reader.vertical.clone(),
            // Leave room for both the title and the table header. The row area
            // only grows to this limit when a long table actually needs it.
            rows_max_height: window.viewport_size().height * 0.68,
        });
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .child(markdown::render_markdown(
                std::slice::from_ref(&reader.table),
                &options,
                metrics,
            ));
        let dismiss =
            cx.listener(|view, _: &gpui::MouseDownEvent, _, cx| view.close_table_reader(cx));
        Some(
            self.modal_with(
                window,
                "table.reader",
                reader.width,
                components::ModalContent {
                    header,
                    subtitle,
                    body: body.into_any_element(),
                    footer: None,
                },
                components::ModalBehaviour {
                    dismiss: Some(Box::new(dismiss)),
                    ..Default::default()
                },
            )
            .tab_group()
            .track_focus(&reader.focus),
        )
    }
}
