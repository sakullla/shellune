//! Static settings and assistant fixtures. No listener, process, secret or configuration write.

use super::*;
use shellune_mcp::{ExternalMcpServerInfo, ExternalMcpTool};

impl ShelluneView {
    /// Preload an online, a failing and a disabled server in memory. Return
    /// the online server's ID so a fixture can select it without changing pages.
    pub(in crate::app::view) fn capture_external_mcp_servers(
        &mut self,
    ) -> Result<ExternalMcpServerId, String> {
        if !self.ext_mcp.library.servers().is_empty() {
            return Err("external MCP capture requires a fresh library".into());
        }
        let mut docs = ExternalMcpServerConfig::new(
            "Team Docs",
            ExternalMcpTransport::StreamableHttp {
                url: "https://docs.example.invalid/mcp".into(),
                allow_insecure_http: false,
                header_keys: vec!["Authorization".into()],
            },
        );
        docs.enabled = true;
        docs.set_tool_grant("publish_page", Some(ExternalMcpGrant::Never));
        let docs_id = docs.id;
        self.ext_mcp.library.capture_insert(docs)?;
        let docs_runtime = self.ext_mcp.runtime_mut(docs_id);
        docs_runtime.status = ExternalMcpServerStatus::Connected {
            server_info: ExternalMcpServerInfo {
                protocol_version: "2025-06-18".into(),
                server_name: Some("Team Docs".into()),
                server_version: Some("1.8.2".into()),
                session_id: None,
                supports_tools: true,
            },
            tools: [
                (
                    "search_pages",
                    "Search titles and content across the workspace.",
                ),
                ("get_page", "Read a page by ID."),
                ("publish_page", "Publish a draft to the team workspace."),
            ]
            .into_iter()
            .map(|(name, description)| ExternalMcpTool {
                name: name.into(),
                description: description.into(),
                input_schema: serde_json::json!({"type":"object"}),
                read_only_hint: Some(name != "publish_page"),
                destructive_hint: None,
            })
            .collect(),
        };

        let mut local = ExternalMcpServerConfig::new(
            "Workspace",
            ExternalMcpTransport::Stdio {
                command: "workspace-mcp".into(),
                args: vec!["--root".into(), "/work/dashboard".into()],
                cwd: None,
                env_keys: Vec::new(),
            },
        );
        local.enabled = true;
        let local_id = local.id;
        self.ext_mcp.library.capture_insert(local)?;
        self.ext_mcp.runtime_mut(local_id).status = ExternalMcpServerStatus::Error {
            message: "workspace-mcp: executable not found".into(),
            stderr: Some("No such file or directory (os error 2)".into()),
        };
        let metrics = ExternalMcpServerConfig::new(
            "Metrics",
            ExternalMcpTransport::StreamableHttp {
                url: "https://metrics.example.invalid/mcp".into(),
                allow_insecure_http: false,
                header_keys: Vec::new(),
            },
        );
        let metrics_id = metrics.id;
        self.ext_mcp.library.capture_insert(metrics)?;
        self.ext_mcp.runtime_mut(metrics_id).status = ExternalMcpServerStatus::Disabled;
        Ok(docs_id)
    }

    /// Shows external MCP settings with an empty library, editor, or sample servers.
    pub fn capture_external_mcp_settings(
        &mut self,
        state: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use crate::app::view::settings::Item;

        self.capture_settings_page(Item::ExternalMcp, cx);
        if matches!(state, "add" | "empty") && !self.ext_mcp.library.servers().is_empty() {
            return Err("external MCP capture requires a fresh library".into());
        }
        if state == "add" {
            self.ext_mcp_open_add_editor(cx);
        } else if state != "empty" {
            let docs_id = self.capture_external_mcp_servers()?;
            self.ext_mcp.runtime_mut(docs_id).tools_expanded = state == "tools";
            if state == "edit" {
                self.ext_mcp_open_edit_editor(docs_id, cx);
            }
            if state == "remove" {
                self.ext_mcp.pending_remove = Some(docs_id);
            }
        }
        cx.notify();
        self.capture_external_mcp_ready(state)
    }

    /// Verifies the selected page, fixture mode and absence of live clients.
    pub fn capture_external_mcp_ready(&self, state: &str) -> Result<(), String> {
        let ready = match state {
            "add" => self
                .ext_mcp
                .editor
                .as_ref()
                .is_some_and(|ed| ed.id.is_none()),
            "edit" => self
                .ext_mcp
                .editor
                .as_ref()
                .is_some_and(|ed| ed.id.is_some()),
            "empty" => self.ext_mcp.library.servers().is_empty(),
            "list" => self.ext_mcp.library.servers().len() == 3,
            "tools" => self
                .ext_mcp
                .runtimes
                .values()
                .any(|entry| entry.tools_expanded),
            "remove" => self.ext_mcp.pending_remove.is_some(),
            _ => false,
        };
        if self.settings_page_id() != ("external-mcp", "external-mcp")
            || !ready
            || self
                .ext_mcp
                .runtimes
                .values()
                .any(|entry| entry.client.is_some())
        {
            return Err(format!("unavailable external MCP capture {state}"));
        }
        Ok(())
    }
}
