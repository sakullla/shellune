//! External MCP draft, validation and connection probe. Probes are transient
//! and never replace the active client or write the Vault.

use super::*;

use shellune_storage::{
    MAX_EXTERNAL_MCP_ARG_CHARS, MAX_EXTERNAL_MCP_ARGS, MAX_EXTERNAL_MCP_COMMAND_CHARS,
    MAX_EXTERNAL_MCP_CWD_CHARS, MAX_EXTERNAL_MCP_KEY_NAME_CHARS, MAX_EXTERNAL_MCP_KEYS_PER_SERVER,
    MAX_EXTERNAL_MCP_NAME_CHARS,
};
use std::collections::{BTreeMap, HashSet};
use std::hash::{BuildHasher, RandomState};

struct Draft {
    server: ExternalMcpServerConfig,
    secrets: Option<VaultMcpClientSecretRecord>,
    secrets_touched: bool,
}

enum DraftProblem {
    Field(SharedString, String),
    VaultLocked,
    Other(String),
}

impl DraftProblem {
    fn field(id: impl Into<SharedString>, text: impl Into<String>) -> Self {
        Self::Field(id.into(), text.into())
    }
}

impl ShelluneView {
    fn ext_mcp_relabel_secret(
        row: &ExternalMcpSecretRow,
        locale: copy::Locale,
        cx: &mut Context<Self>,
    ) {
        let ux = mcp_redesign_ux_for(locale);
        let hint = if row.stored_key.as_deref() == Some(row.key.read(cx).text().trim()) {
            ux.external_secret_kept
        } else {
            ux.external_secret_value
        };
        row.value.update(cx, |f, cx| f.set_placeholder(hint, cx));
    }

    /// Observe edits, not caret or focus changes. A transient, keyed fingerprint
    /// avoids keeping a second copy of a masked field alive in the observer.
    fn ext_mcp_observe(field: &Entity<TextField>, cx: &mut Context<Self>) {
        let state = RandomState::new();
        let mut previous = state.hash_one(field.read(cx).text());
        cx.observe(field, move |this, field, cx| {
            let Some(editor) = this.ext_mcp.editor.as_mut() else {
                return;
            };
            let next = state.hash_one(field.read(cx).text());
            if next != previous {
                previous = next;
                if editor.url == field {
                    editor.confirmed_http_url = None;
                }
                if let Some(row) = editor.secret_rows.iter().find(|row| row.key == field) {
                    Self::ext_mcp_relabel_secret(row, this.workspace.locale(), cx);
                }
                editor.changed();
                cx.notify();
            }
        })
        .detach();
    }

    fn new_ext_mcp_secret_row(
        stored_key: Option<&str>,
        transport: ExternalMcpTransportKind,
        locale: copy::Locale,
        cx: &mut Context<Self>,
    ) -> ExternalMcpSecretRow {
        let ux = mcp_redesign_ux_for(locale);
        let key_hint = match transport {
            ExternalMcpTransportKind::Stdio => "API_KEY",
            ExternalMcpTransportKind::StreamableHttp => "Authorization",
        };
        let key = cx.new(|cx| TextField::with_text(key_hint, stored_key.unwrap_or_default(), cx));
        let value = cx.new(|cx| {
            let hint = if stored_key.is_some() {
                ux.external_secret_kept
            } else {
                ux.external_secret_value
            };
            let mut field = TextField::new(hint, cx);
            field.set_masked(true, cx);
            field
        });
        Self::ext_mcp_observe(&key, cx);
        Self::ext_mcp_observe(&value, cx);
        ExternalMcpSecretRow {
            key,
            value,
            stored_key: stored_key.map(str::to_owned),
        }
    }

    pub(in crate::app::view) fn relabel_external_mcp_fields(&self, cx: &mut Context<Self>) {
        let Some(editor) = self.ext_mcp.editor.as_ref() else {
            return;
        };
        let ux = mcp_redesign_ux_for(self.workspace.locale());
        editor
            .name
            .update(cx, |f, cx| f.set_placeholder(ux.external_name_hint, cx));
        editor
            .cwd
            .update(cx, |f, cx| f.set_placeholder(ux.external_optional, cx));
        for row in editor.secret_rows.iter().chain(&editor.other_secret_rows) {
            Self::ext_mcp_relabel_secret(row, self.workspace.locale(), cx);
        }
    }

    pub(super) fn ext_mcp_open_add_editor(&mut self, cx: &mut Context<Self>) {
        self.ext_mcp_open_editor(None, cx);
    }

    pub(super) fn ext_mcp_open_edit_editor(
        &mut self,
        server_id: ExternalMcpServerId,
        cx: &mut Context<Self>,
    ) {
        if let Some(server) = self.ext_mcp.library.get(server_id).cloned() {
            self.ext_mcp_open_editor(Some(server), cx);
        }
    }

    fn ext_mcp_open_editor(
        &mut self,
        server: Option<ExternalMcpServerConfig>,
        cx: &mut Context<Self>,
    ) {
        if self.ext_mcp.editor.is_some() || self.ext_mcp.library.read_problem().is_some() {
            return;
        }
        let locale = self.workspace.locale();
        let ux = mcp_redesign_ux_for(locale);
        let mut transport_kind = ExternalMcpTransportKind::Stdio;
        let mut command = "";
        let mut args = String::new();
        let mut cwd = "";
        let mut url = "";
        let mut confirmed_http_url = None;
        let mut keys = &[][..];
        let server = server.as_ref();
        match server.map(|server| &server.transport) {
            Some(ExternalMcpTransport::Stdio {
                command: cmd,
                args: argv,
                cwd: dir,
                env_keys,
            }) => {
                command = cmd;
                args = format_stdio_args(argv);
                cwd = dir.as_deref().unwrap_or_default();
                keys = env_keys;
            }
            Some(ExternalMcpTransport::StreamableHttp {
                url: endpoint,
                allow_insecure_http,
                header_keys,
            }) => {
                transport_kind = ExternalMcpTransportKind::StreamableHttp;
                url = endpoint;
                confirmed_http_url = (*allow_insecure_http).then(|| url.to_owned());
                keys = header_keys;
            }
            None => {}
        }
        let name = cx.new(|cx| {
            TextField::with_text(ux.external_name_hint, server.map_or("", |s| &s.name), cx)
        });
        let command = cx.new(|cx| TextField::with_text("npx", command, cx));
        let args = cx.new(|cx| {
            TextField::with_text("-y @modelcontextprotocol/server-filesystem /tmp", args, cx)
        });
        let cwd = cx.new(|cx| TextField::with_text(ux.external_optional, cwd, cx));
        let url = cx.new(|cx| TextField::with_text("https://mcp.example.com/mcp", url, cx));
        let timeout = server
            .and_then(|s| s.timeout_secs)
            .map(|secs| secs.to_string())
            .unwrap_or_default();
        let timeout_secs = cx.new(|cx| TextField::with_text("30", timeout, cx));
        for field in [&name, &command, &args, &cwd, &url, &timeout_secs] {
            Self::ext_mcp_observe(field, cx);
        }
        let secret_rows = keys
            .iter()
            .map(|key| Self::new_ext_mcp_secret_row(Some(key), transport_kind, locale, cx))
            .collect();
        self.ext_mcp.editor = Some(ExternalMcpEditor {
            id: server.map(|s| s.id),
            name,
            transport_kind,
            command,
            args,
            cwd,
            url,
            confirmed_http_url,
            timeout_secs,
            default_grant: server.map_or(ExternalMcpGrant::Ask, |s| s.default_grant),
            enabled: server.is_none_or(|s| s.enabled),
            secret_rows,
            other_secret_rows: Vec::new(),
            problem: None,
            invalid_field: None,
            test_status: None,
            dirty: false,
            saving: false,
            confirm_discard: false,
            previous_offset: self.settings_scroll.offset().y,
        });
        self.ext_mcp.pending_remove = None;
        self.settings_reveal(super::super::settings::Category::ExternalMcp);
        self.ext_mcp_focus("settings.ext_mcp.editor.name");
        cx.notify();
    }

    pub(super) fn ext_mcp_close_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.ext_mcp.editor.take() else {
            return;
        };
        for row in editor.secret_rows.iter().chain(&editor.other_secret_rows) {
            row.value
                .update(cx, |value, cx| value.zeroize_and_clear(cx));
        }
        if self.workspace.destination() == crate::app::nav::Destination::Settings
            && self
                .settings_nav
                .shows_item(super::super::settings::Item::ExternalMcp)
        {
            self.settings_scroll
                .set_offset(gpui::point(px(0.), editor.previous_offset));
            if let Some(id) = editor.id {
                self.ext_mcp_return_to_row(id, "edit");
            } else {
                self.ext_mcp_focus("settings.ext_mcp.add");
            }
        }
        cx.notify();
    }

    pub(super) fn ext_mcp_cancel_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.ext_mcp.editor.as_mut() else {
            return;
        };
        if editor.saving {
            return;
        }
        if !editor.dirty {
            self.ext_mcp_close_editor(cx);
            return;
        }
        editor.confirm_discard = !editor.confirm_discard;
        let target = if editor.confirm_discard {
            "settings.ext_mcp.editor.keep"
        } else {
            "settings.ext_mcp.editor.cancel"
        };
        self.ext_mcp_focus(target);
        cx.notify();
    }

    pub(super) fn ext_mcp_switch_transport(
        &mut self,
        transport: ExternalMcpTransportKind,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.ext_mcp.editor.as_mut() else {
            return;
        };
        if editor.transport_kind == transport {
            return;
        }
        editor.transport_kind = transport;
        std::mem::swap(&mut editor.secret_rows, &mut editor.other_secret_rows);
        editor.changed();
        self.ext_mcp_focus(match transport {
            ExternalMcpTransportKind::Stdio => "settings.ext_mcp.editor.command",
            ExternalMcpTransportKind::StreamableHttp => "settings.ext_mcp.editor.url",
        });
        cx.notify();
    }

    pub(super) fn ext_mcp_add_secret_row(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.ext_mcp.editor.as_mut() else {
            return;
        };
        let row =
            Self::new_ext_mcp_secret_row(None, editor.transport_kind, self.workspace.locale(), cx);
        let index = editor.secret_rows.len();
        editor.secret_rows.push(row);
        editor.changed();
        self.ext_mcp_focus(format!("settings.ext_mcp.editor.secret.{index}.key"));
        cx.notify();
    }

    pub(super) fn ext_mcp_remove_secret_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(editor) = self.ext_mcp.editor.as_mut() else {
            return;
        };
        if index >= editor.secret_rows.len() {
            return;
        }
        let row = editor.secret_rows.remove(index);
        row.value
            .update(cx, |value, cx| value.zeroize_and_clear(cx));
        editor.changed();
        self.ext_mcp_focus("settings.ext_mcp.editor.add_secret");
        cx.notify();
    }

    fn ext_mcp_draft_transport(
        &self,
        editor: &ExternalMcpEditor,
        cx: &gpui::App,
    ) -> Result<ExternalMcpTransport, DraftProblem> {
        let ux = mcp_redesign_ux_for(self.workspace.locale());
        if editor.transport_kind == ExternalMcpTransportKind::StreamableHttp {
            let url = editor.url.read(cx).text().trim();
            let allow_insecure_http = editor.confirmed_http_url.as_deref() == Some(url);
            if shellune_core::check_ai_base_url(url, allow_insecure_http).is_err() {
                let message = if ai_requires_insecure_http_confirmation(url).is_some() {
                    ux.external_no_consent
                } else {
                    ux.external_bad_url
                };
                return Err(DraftProblem::field("settings.ext_mcp.editor.url", message));
            }
            return Ok(ExternalMcpTransport::StreamableHttp {
                url: url.to_owned(),
                allow_insecure_http,
                header_keys: Vec::new(),
            });
        }
        let command = editor.command.read(cx).text().trim();
        if command.is_empty()
            || command.chars().any(char::is_control)
            || command.chars().count() > MAX_EXTERNAL_MCP_COMMAND_CHARS
        {
            return Err(DraftProblem::field(
                "settings.ext_mcp.editor.command",
                ux.external_bad_command,
            ));
        }
        let args = parse_stdio_args(editor.args.read(cx).text());
        if args.len() > MAX_EXTERNAL_MCP_ARGS
            || args
                .iter()
                .any(|arg| arg.contains('\0') || arg.chars().count() > MAX_EXTERNAL_MCP_ARG_CHARS)
        {
            return Err(DraftProblem::field(
                "settings.ext_mcp.editor.args",
                copy::fill(
                    ux.external_bad_args,
                    &[
                        ("count", &MAX_EXTERNAL_MCP_ARGS.to_string()),
                        ("max", &MAX_EXTERNAL_MCP_ARG_CHARS.to_string()),
                    ],
                ),
            ));
        }
        let cwd = editor.cwd.read(cx).text().trim();
        if cwd.chars().any(char::is_control) || cwd.chars().count() > MAX_EXTERNAL_MCP_CWD_CHARS {
            return Err(DraftProblem::field(
                "settings.ext_mcp.editor.cwd",
                copy::fill(
                    ux.external_bad_cwd,
                    &[("max", &MAX_EXTERNAL_MCP_CWD_CHARS.to_string())],
                ),
            ));
        }
        Ok(ExternalMcpTransport::Stdio {
            command: command.to_owned(),
            args,
            cwd: (!cwd.is_empty()).then(|| cwd.to_owned()),
            env_keys: Vec::new(),
        })
    }

    fn ext_mcp_collect_editor(&mut self, cx: &mut Context<Self>) -> Result<Draft, DraftProblem> {
        let ux = mcp_redesign_ux_for(self.workspace.locale());
        let editor = self.ext_mcp.editor.as_ref().expect("the editor is open");
        let name = editor.name.read(cx).text().trim();
        if name.is_empty()
            || name.chars().any(char::is_control)
            || name.chars().count() > MAX_EXTERNAL_MCP_NAME_CHARS
        {
            return Err(DraftProblem::field(
                "settings.ext_mcp.editor.name",
                copy::fill(
                    ux.external_bad_name,
                    &[("max", &MAX_EXTERNAL_MCP_NAME_CHARS.to_string())],
                ),
            ));
        }
        let timeout_secs = parse_external_mcp_timeout(editor.timeout_secs.read(cx).text())
            .map_err(|_| {
                DraftProblem::field("settings.ext_mcp.editor.timeout", ux.external_bad_timeout)
            })?;
        let mut transport = self.ext_mcp_draft_transport(editor, cx)?;
        let (keys, stdio) = match &mut transport {
            ExternalMcpTransport::Stdio { env_keys, .. } => (env_keys, true),
            ExternalMcpTransport::StreamableHttp { header_keys, .. } => (header_keys, false),
        };
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        for (index, row) in editor.secret_rows.iter().enumerate() {
            let key = row.key.read(cx).text().trim();
            let value = row.value.read(cx).text();
            if key.is_empty() && value.is_empty() && row.stored_key.is_none() {
                continue;
            }
            if keys.len() >= MAX_EXTERNAL_MCP_KEYS_PER_SERVER {
                return Err(DraftProblem::field(
                    format!("settings.ext_mcp.editor.secret.{index}.key"),
                    copy::fill(
                        ux.external_key_limit,
                        &[("max", &MAX_EXTERNAL_MCP_KEYS_PER_SERVER.to_string())],
                    ),
                ));
            }
            let (valid, canonical, problem) = if stdio {
                (
                    !key.contains('=') && !key.chars().any(|c| c.is_control() || c.is_whitespace()),
                    key.to_owned(),
                    ux.external_bad_key,
                )
            } else {
                (
                    key.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)),
                    key.to_ascii_lowercase(),
                    ux.external_bad_header,
                )
            };
            if !valid
                || key.is_empty()
                || key.chars().count() > MAX_EXTERNAL_MCP_KEY_NAME_CHARS
                || !seen.insert(canonical)
            {
                return Err(DraftProblem::field(
                    format!("settings.ext_mcp.editor.secret.{index}.key"),
                    problem,
                ));
            }
            if value.contains('\0') || (!stdio && value.contains(['\r', '\n'])) {
                return Err(DraftProblem::field(
                    format!("settings.ext_mcp.editor.secret.{index}.value"),
                    ux.external_bad_value,
                ));
            }
            if value.is_empty() && row.stored_key.as_deref() != Some(key) {
                let message = if row.stored_key.is_some() {
                    ux.external_changed_key
                } else {
                    ux.external_missing_secret
                };
                return Err(DraftProblem::field(
                    format!("settings.ext_mcp.editor.secret.{index}.value"),
                    message,
                ));
            }
            keys.push(key.to_owned());
            rows.push((
                index,
                key.to_owned(),
                (!value.is_empty()).then(|| SecretString::new(value)),
            ));
        }
        let existing = editor.id.and_then(|id| self.ext_mcp.library.get(id));
        let server = ExternalMcpServerConfig {
            id: editor.id.unwrap_or_default(),
            name: name.to_owned(),
            enabled: editor.enabled,
            transport,
            default_grant: editor.default_grant,
            tool_overrides: existing
                .map(|s| s.tool_overrides.clone())
                .unwrap_or_default(),
            timeout_secs,
        };
        server.validate().map_err(DraftProblem::Other)?;

        let had_keys = existing.is_some_and(|s| s.transport.has_vault_keys());
        let keys_changed = existing.is_some_and(|s| {
            s.transport.env_keys() != server.transport.env_keys()
                || s.transport.header_keys() != server.transport.header_keys()
                || s.transport.kind_str() != server.transport.kind_str()
        });
        let secrets_touched =
            (had_keys && keys_changed) || rows.iter().any(|(_, _, value)| value.is_some());
        let saved = if had_keys {
            match self.mcp_client_secret(server.id) {
                Ok(saved) => saved,
                Err(AiVaultKeyError::Locked) => {
                    let _ = self.security_begin(vec![SecurityPending::McpClientSecrets], cx);
                    return Err(DraftProblem::VaultLocked);
                }
                Err(AiVaultKeyError::Opening) => {
                    let _ = self.vault_open_for(SecurityPending::McpClientSecrets, cx);
                    return Err(DraftProblem::Other(ux.external_vault_opening.to_owned()));
                }
                Err(AiVaultKeyError::Problem(reason)) => return Err(DraftProblem::Other(reason)),
            }
        } else {
            None
        };
        let mut env = BTreeMap::new();
        let mut headers = BTreeMap::new();
        for (index, key, value) in rows {
            let value = value.or_else(|| {
                let saved = saved.as_ref()?;
                if stdio {
                    saved.env_value(&key)
                } else {
                    saved.header_value(&key)
                }
                .cloned()
            });
            let Some(value) = value else {
                return Err(DraftProblem::field(
                    format!("settings.ext_mcp.editor.secret.{index}.value"),
                    ux.external_missing_stored,
                ));
            };
            if stdio {
                env.insert(key, value);
            } else {
                headers.insert(key, value);
            }
        }
        let record = VaultMcpClientSecretRecord::new(env, headers);
        Ok(Draft {
            server,
            secrets: (!record.is_empty()).then_some(record),
            secrets_touched,
        })
    }

    fn ext_mcp_validated_draft(&mut self, cx: &mut Context<Self>) -> Option<Draft> {
        let editor = self.ext_mcp.editor.as_mut()?;
        if editor.saving || editor.confirm_discard {
            return None;
        }
        editor.problem = None;
        editor.invalid_field = None;
        editor.test_status = None;
        match self.ext_mcp_collect_editor(cx) {
            Ok(draft) => Some(draft),
            Err(problem) => {
                let editor = self.ext_mcp.editor.as_mut()?;
                match problem {
                    DraftProblem::Field(id, message) => {
                        editor.invalid_field = Some((id.clone(), message));
                        self.ext_mcp_focus(id);
                    }
                    DraftProblem::VaultLocked => {
                        editor.test_status = Some(ExternalMcpTestStatus::VaultLocked)
                    }
                    DraftProblem::Other(reason) => editor.problem = Some(reason),
                }
                cx.notify();
                None
            }
        }
    }

    /// A server ID alone cannot distinguish two consecutive edits of the same server.
    pub(crate) fn ext_mcp_begin_test(&mut self) -> Option<u64> {
        let editor = self.ext_mcp.editor.as_mut()?;
        let generation = self.ext_mcp.next_probe;
        self.ext_mcp.next_probe = generation.wrapping_add(1);
        editor.test_status = Some(ExternalMcpTestStatus::Running { generation });
        Some(generation)
    }

    pub(super) fn ext_mcp_test_editor(&mut self, by_key: bool, cx: &mut Context<Self>) {
        if self.ext_mcp.editor.as_ref().is_some_and(|editor| {
            matches!(
                editor.test_status,
                Some(ExternalMcpTestStatus::Running { .. })
            )
        }) {
            return;
        }
        let Some(draft) = self.ext_mcp_validated_draft(cx) else {
            return;
        };
        let config = match self.ext_mcp_client_config(&draft.server, draft.secrets.as_ref()) {
            Ok(config) => config,
            Err(message) => {
                self.report_ext_mcp_form_error(message, cx);
                return;
            }
        };
        let Some(generation) = self.ext_mcp_begin_test() else {
            return;
        };
        if by_key {
            self.ext_mcp_focus("settings.ext_mcp.editor.cancel");
        }
        let rx = spawn_sftp_operation(async move {
            let result = match ExternalMcpClient::connect(config).await {
                Ok(client) => {
                    let list = client.list_tools().await;
                    client.shutdown().await;
                    list.map(|tools| tools.len()).map_err(|err| err.to_string())
                }
                Err(err) => Err(err.to_string()),
            };
            Ok(result)
        });
        cx.spawn(async move |view, cx| {
            let result = rx.await;
            let _ = view.update(cx, |this, cx| {
                let status = match result {
                    Ok(Ok(Ok(tool_count))) => ExternalMcpTestStatus::Succeeded { tool_count },
                    Ok(Ok(Err(message))) => ExternalMcpTestStatus::Failed { message },
                    Ok(Err(error)) => ExternalMcpTestStatus::Failed {
                        message: error.to_string(),
                    },
                    Err(_) => ExternalMcpTestStatus::Failed {
                        message: mcp_redesign_ux_for(this.workspace.locale())
                            .external_test_cancelled
                            .to_owned(),
                    },
                };
                this.ext_mcp_finish_test(generation, status, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn ext_mcp_finish_test(
        &mut self,
        generation: u64,
        status: ExternalMcpTestStatus,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.ext_mcp.editor.as_mut()
            && editor.test_status == Some(ExternalMcpTestStatus::Running { generation })
        {
            editor.test_status = Some(status);
            cx.notify();
        }
    }

    pub(super) fn ext_mcp_save_editor(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.ext_mcp_validated_draft(cx) else {
            return;
        };
        let id = draft.server.id;
        let should_connect = draft.server.enabled;
        let mut next_book = self.ext_mcp.library.book().clone();
        if let Err(reason) = next_book.upsert(draft.server) {
            self.report_ext_mcp_form_error(reason, cx);
            return;
        }
        let form = McpClientFormSave {
            id,
            next_book,
            should_connect,
        };
        if draft.secrets_touched {
            if let Some(editor) = self.ext_mcp.editor.as_mut() {
                editor.saving = true;
            }
            self.begin_mcp_client_vault_save(form, draft.secrets, cx);
        } else if let Err(reason) = self.finish_ext_mcp_form_save(form, cx) {
            self.report_ext_mcp_form_error(reason, cx);
        }
    }

    /// Commit after Vault persistence so a failed write can be rolled back.
    pub(in crate::app::view) fn finish_ext_mcp_form_save(
        &mut self,
        form: McpClientFormSave,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ext_mcp.library.commit_book(form.next_book)?;
        if self.ext_mcp.editor.is_some() {
            self.ext_mcp_close_editor(cx);
            if let Some(saved) = self.ext_mcp.library.get(form.id) {
                let text = copy::fill(
                    mcp_redesign_ux_for(self.workspace.locale()).external_save_done,
                    &[("name", &saved.name)],
                );
                self.toast(Tone::Positive, text, None, cx);
            }
            if self.workspace.destination() == crate::app::nav::Destination::Settings
                && self
                    .settings_nav
                    .shows_item(super::super::settings::Item::ExternalMcp)
            {
                self.ext_mcp_return_to_row(form.id, "edit");
            }
        }
        if form.should_connect {
            self.ext_mcp_connect_server(form.id, true, cx);
        } else {
            self.ext_mcp_disconnect_server(form.id, cx);
        }
        cx.notify();
        Ok(())
    }

    pub(in crate::app::view) fn report_ext_mcp_form_error(
        &mut self,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.ext_mcp.editor.as_mut() {
            editor.saving = false;
            editor.problem = Some(message);
            self.ext_mcp_focus("settings.ext_mcp.editor.save");
        } else {
            self.toast(Tone::Danger, message, None, cx);
        }
        cx.notify();
    }
}
