//! A command recalled for editing belongs to the original pane. The editor
//! survives a disconnect, so its contents can still be recovered by copying.
use super::*;

pub(super) struct BlockDraft {
    tag: EventTag,
    source: gpui::WeakEntity<TerminalPane>,
    revision: u64,
    destination: String,
    pub(super) area: Entity<TextArea>,
    confirm: Option<(bool, String)>,
    _watch: gpui::Subscription,
}

impl ShelluneView {
    pub(super) fn open_block_draft(
        &mut self,
        pane: &Entity<TerminalPane>,
        command: String,
        cx: &mut Context<Self>,
    ) {
        if self.paste_prompt_open(cx) {
            return;
        }
        let source = pane.read(cx);
        let tag = source.tag();
        let revision = source.input_revision();
        let title = self.tab_trusted_title(tag.session);
        let target = source.command_target();
        let destination = if title == target {
            title
        } else {
            format!("{title} · {target}")
        };
        let area = cx.new(|cx| {
            let mut area = TextArea::new(command, px(PASTE_EDITOR_MAX_HEIGHT), cx);
            area.set_monospace(true, cx);
            area
        });
        let watch = cx.observe(&area, |view, area, cx| {
            if let Some(draft) = &mut view.block_draft
                && draft.area == area
            {
                if let Some((_, text)) = &draft.confirm
                    && text != area.read(cx).text()
                {
                    draft.confirm = None;
                }
                cx.notify();
            }
        });
        self.block_draft = Some(BlockDraft {
            tag,
            revision,
            source: pane.downgrade(),
            destination,
            area,
            confirm: None,
            _watch: watch,
        });
        cx.notify();
    }

    fn draft_destination(&self, cx: &gpui::App) -> Option<Entity<TerminalPane>> {
        let draft = self.block_draft.as_ref()?;
        let pane = draft.source.upgrade()?;
        let id = draft.tag.session;
        (self.active == Some(id)
            && self.workspace.layout().active_session() == Some(id)
            && self.workspace.session(id).is_some_and(|session| {
                session.tag() == draft.tag && session.state().accepts_input()
            })
            && self.workspace.destination() == Destination::LocalShells
            && self.pane_for(id) == Some(&pane)
            && pane.read(cx).can_accept_draft(draft.tag, draft.revision))
        .then_some(pane)
    }

    pub(super) fn close_block_draft(&mut self, cx: &mut Context<Self>) {
        self.block_draft = None;
        self.pane_focus_pending = self.active;
        cx.notify();
    }

    pub(super) fn apply_block_draft(
        &mut self,
        execute: bool,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.draft_destination(cx) else {
            return;
        };
        let Some(draft) = self.block_draft.as_mut() else {
            return;
        };
        let raw = draft.area.read(cx).text();
        let text = crate::app::snippets::body_for_terminal(raw);
        if text.trim().is_empty() || (!execute && !pane.read(cx).can_insert_draft(text)) {
            return;
        }
        if (shellune_terminal::paste_needs_confirmation(raw) || raw.contains('\t'))
            && (!confirmed
                || !draft
                    .confirm
                    .as_ref()
                    .is_some_and(|(run, shown)| *run == execute && shown == raw))
        {
            draft.confirm = Some((execute, raw.to_owned()));
            cx.notify();
            return;
        }
        let text = text.to_owned();
        if pane.update(cx, |pane, cx| pane.write_block_draft(&text, execute, cx)) {
            self.close_block_draft(cx);
        }
    }

    pub(super) fn block_draft_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let draft = self.block_draft.as_ref()?;
        let strings = self.strings();
        let ux = copy::ux_for(self.workspace.locale());
        let labels = copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale());
        let metrics = self.metrics();
        let destination = self.draft_destination(cx);
        let current = draft.area.read(cx).text();
        let confirm = draft
            .confirm
            .as_ref()
            .filter(|(_, text)| text == current)
            .map(|(execute, _)| *execute);
        let has_text = !current.trim().is_empty();
        let insertable = destination.as_ref().is_some_and(|pane| {
            pane.read(cx)
                .can_insert_draft(crate::app::snippets::body_for_terminal(current))
        });
        let (header, subtitle) = self.modal_header(
            Some(Icon::Pencil),
            labels.block_edit.to_owned(),
            None,
            "block.draft.close",
            cx,
            Self::close_block_draft,
        );
        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .w_full()
            .px(metrics.scale(spacing::BASE))
            .pb(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .track_focus(&self.paste_focus)
            .child(
                div()
                    .id("block.draft.target")
                    .truncate()
                    .text_size(metrics.caption_size())
                    .tooltip(components::tooltip(SharedString::from(
                        draft.destination.clone(),
                    )))
                    .child(SharedString::from(draft.destination.clone())),
            )
            .child(
                div()
                    .min_w_0()
                    .w_full()
                    .debug_selector(|| "block.draft.editor".into())
                    .child(draft.area.clone()),
            );
        let mut footer = components::modal_footer(metrics)
            .flex_wrap()
            .child(self.text_button(
                SharedString::from("block.draft.cancel"),
                strings.host_cancel,
                Variant::Ghost,
                cx,
                Self::close_block_draft,
            ))
            .child(self.text_button(
                SharedString::from("block.draft.copy"),
                strings.terminal_copy,
                Variant::Secondary,
                cx,
                |view, cx| {
                    if let Some(draft) = &view.block_draft {
                        let text = draft.area.read(cx).text().to_owned();
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    }
                },
            ));
        if destination.is_none() {
            body = body.child(
                div()
                    .text_size(metrics.caption_size())
                    .child(labels.block_edit_unavailable),
            );
        } else if let Some(run) = confirm {
            body = body.child(
                div()
                    .text_size(metrics.caption_size())
                    .child(labels.block_edit_confirm),
            );
            footer = footer.child(self.text_button(
                SharedString::from("block.draft.confirm"),
                if run {
                    strings.terminal_paste_run_confirm
                } else {
                    strings.terminal_paste_confirm
                },
                Variant::Primary,
                cx,
                move |view, cx| view.apply_block_draft(run, true, cx),
            ));
        } else if has_text {
            if insertable {
                footer = footer.child(self.text_button(
                    SharedString::from("block.draft.insert"),
                    labels.block_edit_insert,
                    Variant::Primary,
                    cx,
                    |view, cx| view.apply_block_draft(false, false, cx),
                ));
            } else {
                body = body.child(
                    div()
                        .text_size(metrics.caption_size())
                        .child(labels.block_edit_run_only),
                );
            }
            footer = footer.child(self.text_button(
                SharedString::from("block.draft.run"),
                ux.snippet_run,
                Variant::Secondary,
                cx,
                |view, cx| view.apply_block_draft(true, false, cx),
            ));
        }
        Some(self.modal(
            window,
            "block.draft",
            620.,
            components::ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(footer),
            },
        ))
    }

    #[cfg(test)]
    pub fn draft_ready_for_test(&self, cx: &gpui::App) -> bool {
        self.draft_destination(cx).is_some()
    }

    #[cfg(test)]
    pub fn block_draft_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.block_draft
            .as_ref()
            .map(|d| d.area.read(cx).text().to_owned())
    }
    #[cfg(test)]
    pub fn edit_block_draft_for_test(&self, text: &str, cx: &mut Context<Self>) {
        self.block_draft
            .as_ref()
            .unwrap()
            .area
            .update(cx, |area, cx| area.replace_all(text, cx));
    }
}
