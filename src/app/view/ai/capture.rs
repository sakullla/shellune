//! Static chat scenes. All source data comes from the isolated capture store.
use super::*;
use crate::app::ai::{AiCaptureState, ChatOverlay};

impl ShelluneView {
    /// Opens the provider editor for a static capture without contacting a provider.
    pub fn capture_ai_provider_editor(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.capture_settings_page(crate::app::view::settings::Item::AiProviders, cx);
        let id = self
            .ai_providers
            .default_provider()
            .map(AiProviderConfig::id)
            .ok_or_else(|| "the AI provider fixture is empty".to_owned())?;
        self.open_edit_ai_provider(id, cx);
        Ok(())
    }

    /// Opens the AI on one static conversation state without contacting a provider.
    ///
    /// The surface is the one a person gets here: the dialog away from a session, the
    /// side panel beside one. A side panel's conversation is its session's, so the
    /// stored global turn is copied into it in memory. The scrolled-up state holds a
    /// frozen partial reply with no request behind it, read from the transcript's top.
    pub fn capture_ai_state(
        &mut self,
        state: crate::app::ai::AiCaptureState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use crate::app::ai::AiCaptureState as State;

        self.open_ai_panel(cx);
        let conversation = self.ai_conversation_id();
        if conversation != "global" && self.ai_history.get(&conversation).is_none() {
            let messages = self
                .ai_history
                .get("global")
                .map(|stored| stored.messages.clone())
                .unwrap_or_default();
            for message in messages {
                self.ai_history
                    .push_message(conversation.clone(), None, message);
            }
        }
        let last_question = self
            .ai_history
            .get(&conversation)
            .and_then(|stored| {
                stored
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == AiMessageRole::User)
                    .map(|message| message.content.clone())
            })
            .ok_or_else(|| "the AI fixture has no question".to_owned())?;
        match state {
            State::Conversation => {}
            State::Usage => self.ai_open_inspector(AiInspectorKind::Usage, window, cx),
            State::ExternalMcp => {
                self.capture_external_mcp_servers()?;
                self.ai_panel
                    .draft_assistant_modes
                    .insert(conversation, true);
                self.ai_open_inspector(AiInspectorKind::ExternalMcp, window, cx);
            }
            State::Activity => {
                let id = self
                    .ai_history
                    .get(&conversation)
                    .and_then(|thread| thread.message_id_at(thread.messages.len().checked_sub(1)?))
                    .ok_or_else(|| "the diagnostic message has no ID".to_owned())?;
                self.ai_panel
                    .plan_cards_expanded
                    .insert((conversation.clone(), id), true);
                self.ai_panel
                    .draft_assistant_modes
                    .insert(conversation, true);
            }
            State::Failure => {
                self.ai_panel.last_requests.insert(
                    conversation.clone(),
                    AiLastRequest {
                        conversation_id: conversation,
                        prompt: last_question,
                        chips: ExplicitContext::new(),
                        failure: Some(
                            "fixture: the provider answered HTTP 503 (service unavailable); \
                             no request was sent"
                                .to_owned(),
                        ),
                        retryable: true,
                        unsupported_tools: false,
                        failure_kind: Some(AiFailureKind::ServiceUnavailable { status: 503 }),
                    },
                );
            }
            State::ScrolledUp | State::Drafting => {
                let provider = self
                    .ai_providers
                    .default_provider()
                    .cloned()
                    .ok_or_else(|| "the AI provider fixture is empty".to_owned())?;
                let model_name = provider.model().to_owned();
                let scope = self.ai_scope_key();
                let mut stream = AiStreamState::new(
                    0,
                    Arc::new(AtomicBool::new(false)),
                    conversation.clone(),
                    scope,
                    self.active,
                    provider,
                    model_name,
                    None,
                    false,
                    String::new(),
                    Vec::new(),
                );
                stream.partial = "Static fixture text standing for a reply that is still \
                              arriving: compare the upstream timeout with the gateway's \
                              before changing the retry policy, then"
                    .to_owned();
                if state == State::Drafting {
                    let last = self
                        .ai_history
                        .get(&conversation)
                        .and_then(|thread| thread.messages.last())
                        .cloned()
                        .ok_or_else(|| "the diagnostics fixture needs a reply".to_owned())?;
                    self.ai_history
                        .update(|book| book.truncate_from(&conversation, 3));
                    self.ai_panel
                        .draft_assistant_modes
                        .insert(conversation.clone(), true);
                    stream.assistant_mode = true;
                    stream.partial = "当前内存压力正常。正在核对磁盘使用量和进程列表。".to_owned();
                    stream.round_partial.clone_from(&stream.partial);
                    stream.step_count = 4;
                    stream.tool_records = last.tool_records;
                    stream.plan = last.plan;
                    stream.running_tool = Some("list_monitor_processes".into());
                    self.ensure_ai_prompt_field(cx);
                    self.ai_sync_composer_draft(&conversation, cx);
                    if let Some(area) = self.ai_panel.prompt.as_ref() {
                        area.update(cx, |area, cx| {
                            area.replace_all("再按内存占用排一下，只列出前五个进程。", cx)
                        });
                    }
                    self.ai_panel.jump_to_bottom();
                } else {
                    self.ai_panel.scroll = gpui::ScrollHandle::new();
                    self.ai_panel.last_scroll_offset = px(0.0);
                    self.ai_panel.follow_bottom = false;
                    self.ai_panel.unread_while_scrolled = true;
                }
                self.ai_panel.streams.insert(conversation, stream);
            }
        }
        cx.notify();
        Ok(())
    }

    /// Whether the requested static AI conversation state is what the surface draws.
    pub fn capture_ai_state_ready(
        &self,
        state: crate::app::ai::AiCaptureState,
        side_panel: bool,
        min_messages: usize,
    ) -> Result<(), String> {
        use crate::app::ai::AiCaptureState as State;

        if side_panel {
            if self.session_side_panel != Some(super::super::SessionSidePanel::Ai) {
                return Err("the AI side panel is not open".to_owned());
            }
        } else if self.workspace.destination() != Destination::Ai
            && self.capture_overlay() != Some("ai")
        {
            return Err("the AI workspace is not open".to_owned());
        }
        let conversation = self.ai_conversation_id();
        let stored = self
            .ai_history
            .get(&conversation)
            .map_or(0, |stored| stored.messages.len());
        if stored < min_messages {
            return Err(format!(
                "the AI conversation holds {stored} messages, not {min_messages}"
            ));
        }
        let slack = self.metrics().scale(AI_FOLLOW_SLACK);
        match state {
            State::Drafting => {
                self.ai_panel
                    .capture_tail
                    .check(self.ai_panel.scroll.bounds(), false)?;
                if self.ai_panel.partial_for(&conversation).is_none()
                    || !self.ai_panel.at_end(slack)
                {
                    return Err("the diagnostic stream has not settled at its end".to_owned());
                }
            }
            State::Conversation | State::Activity | State::Usage | State::ExternalMcp => {
                self.ai_panel
                    .capture_tail
                    .check(self.ai_panel.scroll.bounds(), true)?;
                if state == State::ExternalMcp
                    && (!self.ai_inspector_is(AiInspectorKind::ExternalMcp)
                        || self.ext_mcp.library.servers().is_empty())
                {
                    return Err("the chat's external MCP inspector is missing".to_owned());
                }
                if state == State::Usage && !self.ai_inspector_is(AiInspectorKind::Usage) {
                    return Err("the context inspector is closed".to_owned());
                }
                if state == State::Activity
                    && !self.ai_panel.plan_cards_expanded.values().any(|open| *open)
                {
                    return Err("the diagnostic activity is still closed".to_owned());
                }
                if self.ai_panel.is_streaming() {
                    return Err("the static AI fixture unexpectedly has a reply".to_owned());
                }
                if self.ai_panel.way_down(&conversation, slack).is_some() {
                    return Err("the transcript has not reached its end".to_owned());
                }
            }
            State::Failure => {
                if self.ai_panel.retry_for(&conversation).is_none() {
                    return Err("the failed turn does not offer Retry".to_owned());
                }
            }
            State::ScrolledUp => {
                if self.ai_panel.partial_for(&conversation).is_none() {
                    return Err("the frozen partial reply is not shown".to_owned());
                }
                if self.ai_panel.scroll.max_offset().height <= px(0.0) {
                    return Err("the transcript does not overflow".to_owned());
                }
                if self.ai_panel.scroll.offset().y != px(0.0) {
                    return Err("the transcript is not at its top yet".to_owned());
                }
                if self.ai_panel.way_down(&conversation, slack) != Some(true) {
                    return Err("the way back down does not mark unseen text".to_owned());
                }
            }
        }
        Ok(())
    }

    /// Whether the requested AI fixture is the state the panel or editor renders.
    pub fn capture_ai_ready(&self, messages: Option<usize>, cx: &App) -> Result<(), String> {
        if let Some(expected) = messages {
            if self.workspace.destination() != Destination::Ai
                && self.capture_overlay() != Some("ai")
            {
                return Err("the AI workspace is not open".to_owned());
            }
            let actual = self
                .ai_history
                .get("global")
                .map_or(0, |conversation| conversation.messages.len());
            if actual != expected {
                return Err(format!(
                    "the AI conversation holds {actual} messages, not {expected}"
                ));
            }
            if self.ai_panel.is_streaming() {
                return Err("the static AI fixture unexpectedly has a live stream".to_owned());
            }
            return Ok(());
        }
        if self.settings_page_id() != ("workspace", "ai-providers") {
            return Err("the AI provider settings page is not open".to_owned());
        }
        let editor = self
            .ai_provider_editor
            .as_ref()
            .ok_or_else(|| "no AI provider editor is open".to_owned())?;
        if editor.name.read(cx).text().is_empty() {
            return Err("the AI provider editor did not load its fixture".to_owned());
        }
        Ok(())
    }

    /// Whether the empty page beside a terminal offers both contextual suggestions:
    /// the AI side panel is open on an empty conversation and the terminal holds a
    /// failed command (R11).
    pub fn capture_ai_suggestions_ready(&self, cx: &App) -> Result<(), String> {
        if self.session_side_panel != Some(super::super::SessionSidePanel::Ai) {
            return Err("the AI side panel is not open".to_owned());
        }
        let conversation = self.ai_conversation_id();
        if self
            .ai_history
            .get(&conversation)
            .is_some_and(|stored| !stored.messages.is_empty())
        {
            return Err("the AI conversation is not empty".to_owned());
        }
        if self.ai_panel.is_streaming() {
            return Err("the static AI fixture unexpectedly has a live stream".to_owned());
        }
        if self.ai_empty_terminal_pane().is_none() {
            return Err("no terminal is beside the AI".to_owned());
        }
        if self.ai_latest_failed_block(cx).is_none() {
            return Err("the terminal holds no failed command to suggest".to_owned());
        }
        Ok(())
    }

    /// Whether the full-screen conversation list holds conversations of every date
    /// section, newest first (R12).
    pub fn capture_ai_history_grouped_ready(
        &self,
        messages: usize,
        cx: &App,
    ) -> Result<(), String> {
        self.capture_ai_ready(Some(messages), cx)?;
        let mut updated: Vec<u64> = self
            .ai_history
            .conversations()
            .iter()
            .map(|conv| conv.updated_unix)
            .collect();
        updated.sort_by_key(|unix| std::cmp::Reverse(*unix));
        let today = copy::ai_ux::local_day_number(now_unix());
        let sections = ai_history_sections(&updated, today, copy::ai_ux::local_day_number);
        if sections.len() != 4 {
            return Err(format!(
                "the conversation list falls into {} date sections, not 4",
                sections.len()
            ));
        }
        Ok(())
    }

    pub(crate) fn capture_chat_overlay(
        &mut self,
        scene: ChatOverlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use ChatOverlay::*;
        self.capture_ai_state(AiCaptureState::Conversation, window, cx)?;
        let conversation = self.ai_conversation_id();
        self.ensure_ai_prompt_field(cx);
        self.ai_sync_composer_draft(&conversation, cx);
        self.focus_ai_prompt_pending = matches!(
            scene,
            Slash | Mention | MonitorSamples | Preview | PreviewFile | Loading
        );
        match scene {
            Command | Danger | File | Files | Sessions => {
                let target = self.active.ok_or("expected a display-only session")?;
                self.capture_chat_review(scene, target, cx);
            }
            Delete => self.ask_history_question(AiHistoryAction::Delete, cx),
            Regenerate => self.ask_history_question(AiHistoryAction::Regenerate(1), cx),
            Models => self.ai_open_model_picker(window, cx),
            Providers | AddProvider | ProviderCatalog | LeaveProvider | ProbeFailed => {
                self.open_chat_models(scene == AddProvider, window, cx);
                if !matches!(scene, Providers | AddProvider) {
                    let id = self
                        .ai_providers
                        .default_provider()
                        .ok_or("missing provider")?
                        .id();
                    self.open_edit_ai_provider(id, cx);
                    let editor = self.ai_provider_editor.as_mut().ok_or("missing editor")?;
                    match scene {
                        ProviderCatalog => {
                            editor.models_state = Some(AiModelsFetchState::Loaded {
                                models: (1..=180)
                                    .map(|id| {
                                        format!("gateway/region-{:02}/model-{id:03}", id % 4 + 1)
                                    })
                                    .collect(),
                            });
                            self.set_provider_models_open(true, cx);
                        }
                        LeaveProvider => {
                            editor
                                .model
                                .update(cx, |field, cx| field.set_text("gateway-prod", cx));
                            self.leave_chat_models(cx);
                        }
                        ProbeFailed => {
                            editor.test_state = Some(AiConnectionTestState::Failed {
                                message: "HTTP 404 · Model gpt-fixture is unavailable at the selected endpoint.".to_owned(),
                            });
                        }
                        _ => {}
                    }
                }
            }
            Attach => self.toggle_picker(PickerKind::AiAttach, 0, window, cx),
            Question => self.toggle_picker(
                PickerKind::AiUserMessage(0),
                self.ai_user_menu_items(0).0.len(),
                window,
                cx,
            ),
            Reply => self.toggle_picker(
                PickerKind::AiReplyActions(1),
                self.ai_reply_menu_items(1, cx).0.len(),
                window,
                cx,
            ),
            Code => self.toggle_picker(
                PickerKind::AiCodeMore(1, 0),
                self.ai_code_more_items(1, 0).0.len(),
                window,
                cx,
            ),
            Loading | PreviewFile => {
                let source = FileContextSource::Sftp;
                let label = Some("edge-gateway-01".to_owned());
                let total = if scene == Loading { 16 } else { 1 };
                let details = format!(
                    "server = edge-gateway-01\napi_key = sk-proj-FixtureOnly0123456789012345\n{}",
                    "GET /health HTTP/2 502 upstream timeout after 2000 ms\n".repeat(700)
                );
                for i in 0..total {
                    let path = format!("/srv/gateway/diagnostics/2026-12/access-{i:02}.log");
                    let file = shellune_ai::FileContext::from_text(
                        path,
                        source,
                        label.clone(),
                        &details,
                        None,
                        false,
                    )
                    .map_err(|error| format!("attachment fixture {error:?}"))?;
                    self.ai_panel
                        .push_context_chip_dedup(ContextChip::File(file));
                }
                if scene == Loading {
                    self.ai_panel
                        .incoming_files
                        .push(crate::app::ai::IncomingFile {
                            ticket: uuid::Uuid::new_v4(),
                            conversation: conversation.clone(),
                            path: "/srv/gateway/releases/deployment-current-metadata.json"
                                .to_owned(),
                            source,
                            session_label: label,
                            origin: None,
                            download: None,
                        });
                } else {
                    self.ai_panel.set_preview_chip(Some(0));
                }
                let area = self.ai_panel.prompt.as_ref().ok_or("missing composer")?;
                area.update(cx, |area, cx| {
                    area.replace_all("检查这些日志，哪些请求超时了？", cx)
                });
                window.focus(area.read(cx).focus_handle());
            }
            Slash | Mention | MonitorSamples | Preview => {
                let prompt = match scene {
                    Slash => "/",
                    Mention => "帮我对照 @",
                    MonitorSamples => "分析负载 @monitor",
                    _ => "根据这两份记录，帮我列出下一步检查项。",
                };
                if scene == Preview {
                    let note = self.notes.notes().first().ok_or("expected a note")?.id();
                    self.ai_attach_command_block(CommandBlockContext {
                        command: "curl -I https://status.example.invalid/health".into(),
                        output: "HTTP/2 502\ncontent-type: text/plain\nx-request-id: fixture-321\n\nBad Gateway".into(),
                        exit_code: Some(0),
                        cwd: Some("/srv/gateway".into()),
                        unredacted: false,
                    }, cx);
                    self.ai_attach_note_inline(note, cx);
                    self.ai_panel.preview_chip = Some(0);
                }
                let area = self.ai_panel.prompt.as_ref().ok_or("missing composer")?;
                area.update(cx, |area, cx| area.replace_all(prompt, cx));
                window.focus(area.read(cx).focus_handle());
            }
        }
        cx.notify();
        Ok(())
    }

    pub(crate) fn capture_chat_overlay_ready(
        &self,
        scene: ChatOverlay,
        cx: &App,
    ) -> Result<(), String> {
        use ChatOverlay::*;
        let id = self.ai_conversation_id();
        let stream = self.ai_panel.streams.get(&id);
        let question = self
            .ai_panel
            .history_question
            .as_ref()
            .map(|question| question.action);
        let present = match scene {
            Models => self.picker_is_open(PickerKind::AiProvider),
            Providers => self.chat_models.is_some() && self.ai_provider_editor.is_none(),
            AddProvider => {
                self.chat_models.is_some()
                    && self
                        .ai_provider_editor
                        .as_ref()
                        .is_some_and(|e| e.id.is_none())
            }
            ProviderCatalog => {
                self.chat_models.is_some()
                    && self
                        .ai_provider_editor
                        .as_ref()
                        .is_some_and(|e| e.model_dropdown_open)
            }
            LeaveProvider => self.chat_models.is_some() && self.ai_provider_leave.is_some(),
            ProbeFailed => {
                self.chat_models.is_some()
                    && self.ai_provider_editor.as_ref().is_some_and(|e| {
                        matches!(e.test_state, Some(AiConnectionTestState::Failed { .. }))
                    })
            }
            Attach => self.picker_is_open(PickerKind::AiAttach),
            Loading => {
                self.ai_panel.incoming_files.len() == 1
                    && self.ai_panel.chip_scroll.max_offset().height > px(0.)
                    && self.ai_panel.chip_scroll.offset().y < px(0.)
            }
            PreviewFile => {
                self.ai_panel.preview_chip == Some(0)
                    && self.ai_panel.preview_scroll.max_offset().height > px(0.)
            }
            Preview => {
                self.ai_panel.context.chips().len() == 2 && self.ai_panel.preview_chip == Some(0)
            }
            Slash => !self.ai_slash_matches(cx).is_empty(),
            Mention => !self.ai_mention_matches(cx).is_empty(),
            MonitorSamples => {
                self.ai_mention_matches(cx)
                    .iter()
                    .filter(|item| matches!(item.kind, AiMentionKind::Monitor { .. }))
                    .count()
                    >= 3
            }
            Question => self.picker_is_open(PickerKind::AiUserMessage(0)),
            Reply => self.picker_is_open(PickerKind::AiReplyActions(1)),
            Code => self.picker_is_open(PickerKind::AiCodeMore(1, 0)),
            Delete => question == Some(AiHistoryAction::Delete),
            Regenerate => question == Some(AiHistoryAction::Regenerate(1)),
            Command | Danger | File => stream
                .and_then(|s| s.current_approval.as_ref())
                .is_some_and(|pending| pending.sftp_write_diff.is_some() == (scene == File)),
            Files | Sessions => stream
                .and_then(|s| s.current_multi_file_approval.as_ref())
                .is_some_and(|approval| {
                    approval.items.len() == 3
                        && approval.items.iter().all(|i| i.session_tag.is_some())
                        && (approval.items[0].session_tag != approval.items[2].session_tag)
                            == (scene == Sessions)
                }),
        };
        if !present {
            return Err(format!("expected chat overlay {scene:?}"));
        }
        if stream.is_none() {
            self.capture_ai_state_ready(
                AiCaptureState::Conversation,
                self.ai_side_panel_drawn(),
                2,
            )?;
        }
        Ok(())
    }

    /// The full page of a conversation whose command waits for an answer, with three
    /// messages that came meanwhile.
    pub(crate) fn capture_ai_page_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.capture_chat_overlay(ChatOverlay::Command, window, cx)?;
        self.workspace.select(Destination::Ai);
        for (tone, title, detail) in [
            (
                Tone::Danger,
                "build-01",
                "Connection lost: the server closed the connection",
            ),
            (
                Tone::Warning,
                "api-02",
                "Upload paused: 2 files already exist",
            ),
            (Tone::Positive, "Saved", ""),
        ] {
            let detail = (!detail.is_empty()).then(|| detail.to_owned());
            self.toast(tone, title, detail, cx);
        }
        Ok(())
    }

    pub(crate) fn capture_ai_page_review_ready(&self) -> Result<(), String> {
        (self.ai_page_review_drawn() && self.capture_toast_count() == 3)
            .then_some(())
            .ok_or_else(|| "the page shows no waiting request with three messages".to_owned())
    }

    fn capture_chat_review(
        &mut self,
        scene: ChatOverlay,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let id = self.ai_seed_approval_stream(session_id);
        self.ai_panel.draft_assistant_modes.insert(id.clone(), true);
        let path = "/srv/gateway/config/upstream.conf";
        let before = "keepalive 16;\nkeepalive_timeout 30;\n";
        let after = "keepalive 32;\nkeepalive_timeout 65;\nkeepalive_requests 1000;\n";
        let preview = SftpWritePreview::modified(before.to_owned(), after);
        match scene {
            ChatOverlay::Command | ChatOverlay::Danger => {
                let command = if scene == ChatOverlay::Danger {
                    crate::app::capture::scenarios::DANGEROUS_COMMAND
                } else {
                    "journalctl --unit gateway --since '15 minutes ago' --no-pager | tail -n 60"
                };
                let operation = ApprovalOperation::ExecuteTerminalCommand {
                    session_id: session_id.to_string(),
                    session_label: self.tab_trusted_title(session_id),
                    command: command.to_owned(),
                };
                let ctx = ApprovalContext::default();
                let risk = assess_approval_risk_with_context(&operation, ctx);
                let call = AiToolCall::new(
                    "inspect_gateway",
                    "execute_terminal_command",
                    serde_json::json!({"session_id": session_id.to_string(),"command": command})
                        .to_string(),
                );
                self.ai_present_write_approval(&id, call, operation, ctx, risk, None, None, cx);
            }
            ChatOverlay::File => {
                self.ai_present_sftp_write_approval_for_test(session_id, path, after, preview, cx)
            }
            ChatOverlay::Sessions => {
                let second = self
                    .panes
                    .iter()
                    .find(|p| p.tag.session != session_id)
                    .expect("second fixture session")
                    .tag
                    .session;
                let log = "access_log /var/log/nginx/access.log combined;\n";
                self.ai_present_review_files(
                    vec![
                        (session_id, path.into(), after.into(), preview),
                        (
                            session_id,
                            "/srv/gateway/config/logging.conf".into(),
                            log.into(),
                            SftpWritePreview::new_file(log),
                        ),
                        (
                            second,
                            path.into(),
                            after.into(),
                            SftpWritePreview::modified(before.to_owned(), after),
                        ),
                    ],
                    cx,
                );
            }
            ChatOverlay::Files => {
                let log = "access_log /var/log/nginx/access.log combined;\n";
                let health = "location /health { return 200; }\n";
                self.ai_present_multi_file_approval_for_test(
                    session_id,
                    vec![
                        (path.into(), after.into(), preview),
                        (
                            "/srv/gateway/config/logging.conf".into(),
                            log.into(),
                            SftpWritePreview::new_file(log),
                        ),
                        (
                            "/srv/gateway/config/health.conf".into(),
                            health.into(),
                            SftpWritePreview::new_file(health),
                        ),
                    ],
                    cx,
                );
            }
            _ => unreachable!("unexpected approval case"),
        }
    }
}
