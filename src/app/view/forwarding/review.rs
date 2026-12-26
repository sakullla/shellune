//! Each question applies only to the saved routes or live listeners it showed.
use super::super::home::ResumeIdentity;
use super::*;
use indexmap::IndexMap;

pub(in crate::app::view) struct StartReview {
    rules: Vec<ForwardRule>,
    routes: IndexMap<HostId, Option<ResumeIdentity>>,
    questions: Vec<usize>,
    current: usize,
}

impl StartReview {
    pub(super) fn rule(&self) -> &ForwardRule {
        &self.rules[self.questions[self.current]]
    }

    pub(super) fn progress(&self) -> (usize, usize, usize) {
        (self.current + 1, self.questions.len(), self.rules.len())
    }

    fn unchanged(&self, view: &ShelluneView) -> bool {
        self.rules.iter().all(|rule| {
            view.forwards.book().rule(rule.id()) == Some(rule)
                && !view.forwards.phase_for(rule.id()).is_active()
        }) && self.routes.iter().all(|(&id, route)| {
            view.book
                .host(id)
                .and_then(|h| ResumeIdentity::saved_ssh(h, &view.book))
                == *route
        })
    }
}

pub(in crate::app::view) struct StopRequest {
    pub(super) host: HostId,
    runs: Vec<(ForwardId, (SessionId, u64))>,
}

impl StopRequest {
    pub(super) fn count(&self) -> usize {
        self.runs.len()
    }
}

pub(in crate::app::view) struct DeleteRequest {
    pub(super) rule: ForwardRule,
    pub(super) action: ForwardConfirm,
    run: Option<(SessionId, u64)>,
}

impl ShelluneView {
    fn forward_changed(&mut self, cx: &mut Context<Self>) {
        let words = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        self.report_forward_action_error(words.fwd_changed.to_owned(), cx);
        cx.notify();
    }

    pub(super) fn start_forward(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        if let Some(rule) = self.forwards.book().rule(id).cloned() {
            self.request_forward_start(vec![rule], cx);
        }
    }

    pub(super) fn start_host_forwards(&mut self, host: HostId, cx: &mut Context<Self>) {
        let rules = self
            .forwards
            .book()
            .rules()
            .iter()
            .filter(|r| r.host() == host)
            .cloned()
            .collect();
        self.request_forward_start(rules, cx);
    }

    pub(in crate::app::view) fn restart_dropped_forwards(&mut self, cx: &mut Context<Self>) {
        self.request_forward_start(self.forwards.dropped_rules(), cx);
    }

    /// Don't open half a batch while another rule is still awaiting consent.
    fn request_forward_start(&mut self, mut rules: Vec<ForwardRule>, cx: &mut Context<Self>) {
        rules.retain(|rule| !self.forwards.phase_for(rule.id()).is_active());
        if rules.is_empty() {
            return;
        }
        self.forwards.clear_action_error();
        let questions: Vec<_> = rules
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.needs_exposure_confirmation().then_some(i))
            .collect();
        if questions.is_empty() {
            self.start_reviewed_forwards(rules, cx);
            return;
        }
        let mut routes = IndexMap::new();
        for rule in &rules {
            routes.entry(rule.host()).or_insert_with(|| {
                self.book
                    .host(rule.host())
                    .and_then(|h| ResumeIdentity::saved_ssh(h, &self.book))
            });
        }
        self.pending_exposure = Some(StartReview {
            rules,
            routes,
            questions,
            current: 0,
        });
        cx.notify();
    }

    pub(super) fn confirm_forward_exposure(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        let Some(mut review) = self.pending_exposure.take_if(|r| r.rule().id() == id) else {
            return;
        };
        if !review.unchanged(self) {
            self.forward_changed(cx);
            return;
        }
        review.current += 1;
        if review.current < review.questions.len() {
            self.pending_exposure = Some(review);
            cx.notify();
            return;
        }
        self.start_reviewed_forwards(review.rules, cx);
    }

    pub(in crate::app::view) fn cancel_forward_exposure(&mut self, cx: &mut Context<Self>) {
        self.pending_exposure = None;
        self.forwards.cancel_exposure();
        cx.notify();
    }

    /// A reviewed group uses a single SSH dial per disconnected host. Keep
    /// the entire rule through authentication so a later edit cannot inherit consent.
    fn start_reviewed_forwards(&mut self, rules: Vec<ForwardRule>, cx: &mut Context<Self>) {
        let mut by_host: IndexMap<HostId, Vec<ForwardRule>> = IndexMap::new();
        for rule in rules {
            by_host.entry(rule.host()).or_default().push(rule);
        }
        let mut connecting = 0usize;
        let mut resumed = 0usize;
        let mut missing_hosts = 0usize;
        for (host, rules) in by_host {
            if let Some(session) = self.carrier_for_host(host) {
                resumed += rules.len();
                self.start_pending_forwards_for(session, rules, cx);
            } else if let Some(saved) = self.book.host(host).cloned() {
                connecting += 1;
                self.park_focused_form();
                self.active_forward_dial = Some((host, rules));
                self.open_remote_after_park(&saved, cx);
            } else {
                missing_hosts += 1;
            }
        }
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        if missing_hosts > 0 {
            self.report_forward_action_error(wb.fwd_missing_route.to_owned(), cx);
        } else if connecting > 1 {
            let message = copy::fill(
                wb.fwd_reconnecting,
                &[
                    ("hosts", &connecting.to_string()),
                    ("resumed", &resumed.to_string()),
                ],
            );
            self.toast(Tone::Accent, message, None, cx);
        }
        self.sync_forward_section();
        cx.notify();
    }

    pub(in crate::app::view) fn start_pending_forwards_for(
        &mut self,
        session: SessionId,
        pending: Vec<ForwardRule>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for rule in pending {
            let id = rule.id();
            if self.forwards.book().rule(id) != Some(&rule)
                || self.forwards.phase_for(id).is_active()
                || self
                    .workspace
                    .session(session)
                    .and_then(|live| self.current_ssh_route(rule.host(), live))
                    .is_none()
            {
                changed = true;
                continue;
            }
            if rule.needs_exposure_confirmation() {
                self.forwards.confirm_exposure(id);
            }
            match self.forwards.prepare_start(id, Some(session)) {
                Ok(ForwardStart::Ready { session, spec }) => {
                    if !self.forwards.send(session, ForwardCommand::Start(spec)) {
                        self.forwards.detach(session);
                        break;
                    }
                }
                Ok(ForwardStart::Exposure { .. } | ForwardStart::Connection { .. }) | Err(_) => {
                    changed = true;
                }
            }
        }
        if changed {
            self.forward_changed(cx);
        }
        self.watch_forwards(cx);
        self.sync_forward_section();
    }

    pub(super) fn ask_stop_host_forwards(&mut self, host: HostId, cx: &mut Context<Self>) {
        let runs: Vec<_> = self
            .forwards
            .active_ids_for_host(host)
            .into_iter()
            .filter_map(|id| Some((id, self.forwards.phase_for(id).run()?)))
            .collect();
        if !runs.is_empty() {
            self.forward_stop_all_confirm = Some(StopRequest { host, runs });
            self.forward_confirm = None;
            cx.notify();
        }
    }

    pub(super) fn stop_host_forwards(&mut self, host: HostId, cx: &mut Context<Self>) {
        let Some(request) = self.forward_stop_all_confirm.take() else {
            return;
        };
        if request.host != host {
            self.forward_changed(cx);
            return;
        }
        self.forwards.clear_action_error();
        for (id, run) in request.runs {
            if self.forwards.phase_for(id).run() == Some(run) {
                let _ = self.forwards.stop_one(id);
            }
        }
        self.sync_forward_section();
        self.watch_forwards(cx);
        cx.notify();
    }

    pub(in crate::app::view) fn ask_forward(
        &mut self,
        id: ForwardId,
        action: ForwardConfirm,
        cx: &mut Context<Self>,
    ) {
        let Some(rule) = self.forwards.book().rule(id).cloned() else {
            return;
        };
        self.forward_stop_all_confirm = None;
        self.forward_confirm = Some(DeleteRequest {
            rule,
            action,
            run: self.forwards.phase_for(id).run(),
        });
        cx.notify();
    }

    pub(in crate::app::view) fn cancel_forward_confirm(&mut self, cx: &mut Context<Self>) {
        self.forward_confirm = None;
        self.forward_stop_all_confirm = None;
        cx.notify();
    }

    pub(super) fn confirm_forward(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        let Some(request) = self.forward_confirm.take() else {
            return;
        };
        if request.rule.id() != id
            || self.forwards.book().rule(id) != Some(&request.rule)
            || self
                .forwards
                .phase_for(id)
                .run()
                .is_some_and(|run| Some(run) != request.run)
        {
            self.forward_changed(cx);
            return;
        }
        match request.action {
            ForwardConfirm::Delete => self.delete_forward(id, cx),
        }
        cx.notify();
    }
}
