//! Pending approvals backed by a static stream without a provider request.
use super::*;

impl ShelluneView {
    #[cfg(test)]
    pub(crate) fn ai_provider_editor_for_test(&self) -> &AiProviderEditor {
        self.ai_provider_editor.as_ref().expect("provider editor")
    }

    pub(super) fn ai_seed_approval_stream(&mut self, session_id: SessionId) -> String {
        let conv_id = self.ai_conversation_id();
        let scope = self.ai_scope_key();
        let provider = self
            .ai_providers
            .default_provider()
            .cloned()
            .unwrap_or_else(|| {
                AiProviderConfig::new(
                    "Test",
                    AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:1/v1",
                    "test-model",
                    false,
                    true,
                )
                .expect("test provider")
            });
        let model = provider.model().to_owned();
        if !self.ai_panel.streams.contains_key(&conv_id) {
            let request_id = self.ai_panel.next_request_id;
            self.ai_panel.next_request_id += 1;
            self.ai_panel.streams.insert(
                conv_id.clone(),
                AiStreamState::new(
                    request_id,
                    Arc::new(AtomicBool::new(false)),
                    conv_id.clone(),
                    scope,
                    Some(session_id),
                    provider,
                    model,
                    None,
                    true,
                    String::new(),
                    Vec::new(),
                ),
            );
        }
        conv_id
    }

    pub(crate) fn ai_present_sftp_write_approval_for_test(
        &mut self,
        session_id: SessionId,
        remote_path: impl Into<String>,
        content: impl Into<String>,
        preview: SftpWritePreview,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_seed_approval_stream(session_id);
        let session_label = self.tab_trusted_title(session_id);
        let remote_path = remote_path.into();
        let content = content.into();
        let operation = ApprovalOperation::SftpWriteFile {
            session_id: session_id.to_string(),
            session_label,
            remote_path: remote_path.clone(),
            content: content.clone(),
        };
        let risk = assess_approval_risk_with_context(&operation, ApprovalContext::default());
        let call = AiToolCall::new(
            "call_sftp_write_test",
            "sftp_write_file",
            serde_json::json!({
                "session_id": session_id.to_string(),
                "path": remote_path,
                "content": content,
            })
            .to_string(),
        );
        self.ai_present_write_approval(
            &conv_id,
            call,
            operation,
            ApprovalContext::default(),
            risk,
            None,
            Some(preview),
            cx,
        );
    }

    pub(crate) fn ai_present_multi_file_approval_for_test(
        &mut self,
        session_id: SessionId,
        files: Vec<(String, String, SftpWritePreview)>,
        cx: &mut Context<Self>,
    ) {
        let files = files
            .into_iter()
            .map(|(path, body, preview)| (session_id, path, body, preview))
            .collect();
        self.ai_present_review_files(files, cx);
    }

    pub(crate) fn ai_present_review_files(
        &mut self,
        files: Vec<(SessionId, String, String, SftpWritePreview)>,
        cx: &mut Context<Self>,
    ) {
        let conv_id = self.ai_seed_approval_stream(files.first().expect("review files").0);
        let mut calls = Vec::with_capacity(files.len());
        let mut entries = Vec::with_capacity(files.len());
        for (idx, (session_id, remote_path, content, preview)) in files.into_iter().enumerate() {
            let session_label = self.tab_trusted_title(session_id);
            let session_tag = self
                .internal_tool_preflight_terminal(&session_id.to_string(), cx)
                .ok()
                .and_then(|info| info.session_tag);
            let op = ApprovalOperation::SftpWriteFile {
                session_id: session_id.to_string(),
                session_label,
                remote_path: remote_path.clone(),
                content: content.clone(),
            };
            let risk = assess_approval_risk_with_context(&op, ApprovalContext::default());
            let call = AiToolCall::new(
                format!("call_multi_sftp_{idx}"),
                "sftp_write_file",
                serde_json::json!({
                    "session_id": session_id.to_string(),
                    "path": remote_path,
                    "content": content,
                })
                .to_string(),
            );
            calls.push(call.clone());
            entries.push((
                call,
                op,
                ApprovalContext::default(),
                risk,
                session_tag,
                preview,
            ));
        }
        if let Some(stream) = self.ai_panel.streams.get_mut(&conv_id) {
            stream.record_plan_calls(&calls);
        }
        self.ai_present_multi_file_batch(&conv_id, entries, cx);
    }
}
