//! Telnet sessions in the shell: what a saved Telnet record becomes when a pane runs
//! it (R6).
//!
//! The protocol and the session live in `shellune_telnet`; this module is the layer
//! between that session and the window, and it holds only the decisions a window
//! makes:
//!
//! * [`TelnetLink`] - one live session as a terminal pane drives it, together with
//!   the SSH jump chain that carries it when the record names jump hosts. Closing the
//!   link closes both, so a forwarded channel never outlives its terminal;
//! * [`TelnetAttempt`] - the way to one session, from the first jump hop (or the
//!   first byte of a direct dial) to the moment the stream is open. It is polled by
//!   the window and states one outcome: a live link, or the reason there is none;
//! * [`encrypted_route`] - whether a session is carried through SSH, which is what
//!   decides whether the session bar keeps saying "Unencrypted".
//!
//! A jump chain is dialled without asking anything: a hop whose identity is not
//! trusted yet, whose sign-in needs typing, or that would run a ProxyCommand stops
//! the attempt with a sentence that says what to do, instead of a question the
//! Telnet form has no place for. Every such hop can be fixed once through its own SSH
//! connection.

use shellune_core::{ForwardId, ForwardKind, HostConfig, HostId, TelnetConfig};
use shellune_ssh::{
    ChainEvent, ChainSession, ForwardCommand, ForwardEvent, ForwardLink, ForwardSpec,
};
use shellune_telnet::{ConnectRequest, PtySize, TelnetEvent, TelnetSession};

use crate::app::copy::{self, Locale};

/// Where the jump chain lets the Telnet connection in on this computer: the forward
/// listens on the loopback address only, on a port the system picks.
const LOOPBACK: &str = "127.0.0.1";

/// Whether a Telnet session to `config` is carried through SSH (R6).
///
/// With jump hosts, everything up to the last jump host is an SSH connection; a
/// direct dial (with or without a proxy) is plain text all the way.
#[must_use]
pub fn encrypted_route(config: &TelnetConfig) -> bool {
    !config.jumps().is_empty()
}

/// `host:port` of a Telnet endpoint, the way the pane and its messages name it.
#[must_use]
pub fn endpoint_label(config: &TelnetConfig) -> String {
    let address = config.address();
    if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{}", config.port())
    } else {
        format!("{address}:{}", config.port())
    }
}

/// The SSH jump chain one Telnet connection travels through.
///
/// It keeps the forwarded port open for as long as the session runs: dropping it
/// closes the chain, which closes the channel the Telnet bytes travel in.
pub struct TelnetCarrier {
    chain: ChainSession,
    forwards: Option<ForwardLink>,
}

impl TelnetCarrier {
    /// Why the chain stopped, when it did since the last look.
    fn take_failure(&mut self) -> Option<String> {
        let mut failure = None;
        for event in self.chain.drain() {
            if let ChainEvent::Failed(reason) = event {
                failure = Some(reason.to_string());
            }
        }
        if let Some(link) = self.forwards.as_mut() {
            for event in link.drain() {
                if matches!(event, ForwardEvent::CarrierLost) {
                    failure.get_or_insert_with(|| {
                        shellune_ssh::ForwardFailure::CarrierLost.to_string()
                    });
                }
            }
        }
        failure
    }

    fn close(&mut self) {
        self.forwards = None;
        self.chain.close();
    }
}

/// One live Telnet session, and the jump chain under it when there is one.
pub struct TelnetLink {
    session: TelnetSession,
    carrier: Option<TelnetCarrier>,
}

impl std::fmt::Debug for TelnetLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TelnetLink")
            .field("session", &self.session)
            .field("jumps", &self.carrier.is_some())
            .finish_non_exhaustive()
    }
}

/// What a Telnet link reported, in the pane's terms.
pub enum LinkEvent {
    /// Terminal output.
    Data(Vec<u8>),
    /// The remote end closed the connection.
    Exited,
    /// The connection stopped, and why.
    Lost(String),
}

impl TelnetLink {
    /// Queues typed bytes without blocking; `Ok(false)` means the input budget is full.
    ///
    /// # Errors
    ///
    /// Returns the reason when the session is closed.
    pub fn try_write(&mut self, bytes: &[u8]) -> Result<bool, String> {
        self.session.try_write(bytes)
    }

    /// Reports the new window size to the remote end (NAWS).
    ///
    /// # Errors
    ///
    /// Returns the reason when the session is closed.
    pub fn resize(&mut self, size: PtySize) -> Result<(), String> {
        self.session.resize(size)
    }

    /// The wakeup of the pane that reads this link.
    #[must_use]
    pub fn output_ready(&self) -> shellune_telnet::OutputReady {
        self.session.output_ready()
    }

    /// A bounded batch of what happened since the last call.
    pub fn drain(&mut self) -> Vec<LinkEvent> {
        let mut events: Vec<LinkEvent> = self
            .session
            .drain()
            .into_iter()
            .filter_map(link_event)
            .collect();
        // A chain that dropped under a live session ends it with the chain's own
        // reason, which names the hop; the Telnet side would only see a closed socket.
        if let Some(reason) = self.carrier.as_mut().and_then(TelnetCarrier::take_failure) {
            events.push(LinkEvent::Lost(reason));
        }
        events
    }

    /// Ends the session and the chain that carries it. Idempotent.
    pub fn close(&mut self) {
        self.session.close();
        if let Some(carrier) = self.carrier.as_mut() {
            carrier.close();
        }
    }
}

impl Drop for TelnetLink {
    fn drop(&mut self) {
        self.close();
    }
}

fn link_event(event: TelnetEvent) -> Option<LinkEvent> {
    match event {
        TelnetEvent::Data(bytes) => Some(LinkEvent::Data(bytes)),
        TelnetEvent::Exited => Some(LinkEvent::Exited),
        TelnetEvent::Lost { reason } => Some(LinkEvent::Lost(reason)),
        TelnetEvent::Failed(error) => Some(LinkEvent::Lost(error.to_string())),
        TelnetEvent::Connected => None,
    }
}

/// What one poll of an attempt came to.
pub enum AttemptOutcome {
    /// Still on its way.
    Pending,
    /// The stream is open; the events that arrived with the notice are the first
    /// output and go to the terminal as they are.
    Connected(Box<TelnetLink>, Vec<LinkEvent>),
    /// The attempt ended without a session, and why.
    Failed(String),
}

/// Where an attempt is.
enum Stage {
    /// The jump chain is being dialled.
    Chain(TelnetCarrier),
    /// The last jump host is opening the forward to the device.
    Forward(TelnetCarrier, ForwardId),
    /// The Telnet stream is being opened.
    Telnet(TelnetSession, Option<TelnetCarrier>),
    /// Nothing is left: the attempt ended.
    Done,
}

/// The way to one Telnet session (R6).
pub struct TelnetAttempt {
    stage: Stage,
    host: String,
    port: u16,
    target: String,
    size: PtySize,
    locale: Locale,
    /// The name of every hop by its id, for the sentences about a hop.
    hop_names: Vec<(HostId, String)>,
}

impl TelnetAttempt {
    /// A direct connection: straight over TCP, or through the record's proxy when
    /// `request` carries one.
    #[must_use]
    pub fn direct(config: &TelnetConfig, request: ConnectRequest, locale: Locale) -> Self {
        let size = PtySize::new(100, 30);
        Self {
            stage: Stage::Telnet(TelnetSession::connect(request), None),
            host: config.address().to_owned(),
            port: config.port().get(),
            target: endpoint_label(config),
            size,
            locale,
            hop_names: Vec::new(),
        }
    }

    /// A connection through a jump chain that is already dialling.
    #[must_use]
    pub fn through_chain(
        config: &TelnetConfig,
        chain: ChainSession,
        hops: &[HostConfig],
        size: PtySize,
        locale: Locale,
    ) -> Self {
        Self {
            stage: Stage::Chain(TelnetCarrier {
                chain,
                forwards: None,
            }),
            host: config.address().to_owned(),
            port: config.port().get(),
            target: endpoint_label(config),
            size,
            locale,
            hop_names: hops
                .iter()
                .map(|host| (host.id(), host.name().to_owned()))
                .collect(),
        }
    }

    /// `host:port` of the device, for messages.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    fn hop_name(&self, id: HostId) -> String {
        self.hop_names
            .iter()
            .find(|(hop, _)| *hop == id)
            .map_or_else(|| id.to_string(), |(_, name)| name.clone())
    }

    fn fail(&mut self, reason: String) -> AttemptOutcome {
        self.cancel();
        AttemptOutcome::Failed(reason)
    }

    /// Looks at what happened since the last poll and moves the attempt on.
    pub fn poll(&mut self) -> AttemptOutcome {
        let strings = copy::telnet_for(self.locale);
        loop {
            match std::mem::replace(&mut self.stage, Stage::Done) {
                Stage::Done => return AttemptOutcome::Failed(String::new()),
                Stage::Chain(mut carrier) => {
                    let mut connected = false;
                    for event in carrier.chain.drain() {
                        match event {
                            ChainEvent::Connected { .. } => connected = true,
                            ChainEvent::HostKeyPrompt { hop, .. } => {
                                let _ = carrier.chain.answer_host_key(hop.host_id, false);
                                self.stage = Stage::Chain(carrier);
                                let reason = strings
                                    .jump_untrusted
                                    .replace("{name}", &self.hop_name(hop.host_id));
                                return self.fail(reason);
                            }
                            ChainEvent::ProxyConfirmation { hop, .. } => {
                                let _ = carrier.chain.confirm_proxy(hop.host_id, false);
                                self.stage = Stage::Chain(carrier);
                                let reason = strings
                                    .jump_proxy_command
                                    .replace("{name}", &self.hop_name(hop.host_id));
                                return self.fail(reason);
                            }
                            ChainEvent::AuthChallenge { hop, .. } => {
                                self.stage = Stage::Chain(carrier);
                                let reason = strings
                                    .jump_needs_sign_in
                                    .replace("{name}", &self.hop_name(hop.host_id));
                                return self.fail(reason);
                            }
                            ChainEvent::Failed(failure) => {
                                self.stage = Stage::Chain(carrier);
                                return self.fail(failure.to_string());
                            }
                            _ => {}
                        }
                    }
                    if !connected {
                        self.stage = Stage::Chain(carrier);
                        return AttemptOutcome::Pending;
                    }
                    // The last jump host is in: it opens a forward on this computer's
                    // loopback address to the device, and Telnet goes through it.
                    let Some(mut link) = carrier.chain.take_forward_link() else {
                        self.stage = Stage::Chain(carrier);
                        let reason = strings
                            .jump_forward_failed
                            .replace("{reason}", "the connection has no forwarding side");
                        return self.fail(reason);
                    };
                    let id = ForwardId::new();
                    let started = link.send(ForwardCommand::Start(ForwardSpec {
                        id,
                        generation: 1,
                        kind: ForwardKind::Local,
                        listen_host: LOOPBACK.to_owned(),
                        listen_port: 0,
                        target_host: Some(self.host.clone()),
                        target_port: Some(self.port),
                    }));
                    carrier.forwards = Some(link);
                    self.stage = Stage::Forward(carrier, id);
                    if !started {
                        let reason = strings.jump_forward_failed.replace(
                            "{reason}",
                            &shellune_ssh::ForwardFailure::CarrierLost.to_string(),
                        );
                        return self.fail(reason);
                    }
                }
                Stage::Forward(mut carrier, id) => {
                    for event in carrier.chain.drain() {
                        if let ChainEvent::Failed(failure) = event {
                            self.stage = Stage::Forward(carrier, id);
                            return self.fail(failure.to_string());
                        }
                    }
                    let events = carrier
                        .forwards
                        .as_mut()
                        .map(ForwardLink::drain)
                        .unwrap_or_default();
                    let mut port = None;
                    for event in events {
                        match event {
                            ForwardEvent::Listening {
                                id: rule,
                                port: bound,
                                ..
                            } if rule == id => port = Some(bound),
                            ForwardEvent::Failed {
                                id: rule, failure, ..
                            } if rule == id => {
                                self.stage = Stage::Forward(carrier, id);
                                let reason = strings
                                    .jump_forward_failed
                                    .replace("{reason}", &failure.to_string());
                                return self.fail(reason);
                            }
                            ForwardEvent::CarrierLost => {
                                self.stage = Stage::Forward(carrier, id);
                                let reason = strings.jump_forward_failed.replace(
                                    "{reason}",
                                    &shellune_ssh::ForwardFailure::CarrierLost.to_string(),
                                );
                                return self.fail(reason);
                            }
                            _ => {}
                        }
                    }
                    let Some(port) = port else {
                        self.stage = Stage::Forward(carrier, id);
                        return AttemptOutcome::Pending;
                    };
                    let request = ConnectRequest::new(LOOPBACK, port, self.size);
                    self.stage = Stage::Telnet(TelnetSession::connect(request), Some(carrier));
                }
                Stage::Telnet(mut session, carrier) => {
                    let mut connected = false;
                    let mut after = Vec::new();
                    let mut failed = None;
                    for event in session.drain() {
                        match event {
                            TelnetEvent::Connected => connected = true,
                            TelnetEvent::Failed(error) => failed = Some(error.to_string()),
                            other if connected => after.extend(link_event(other)),
                            other => {
                                if let Some(LinkEvent::Lost(reason)) = link_event(other) {
                                    failed = Some(reason);
                                }
                            }
                        }
                    }
                    if connected {
                        return AttemptOutcome::Connected(
                            Box::new(TelnetLink { session, carrier }),
                            after,
                        );
                    }
                    self.stage = Stage::Telnet(session, carrier);
                    if let Some(reason) = failed {
                        let reason = strings
                            .connect_failed
                            .replace("{target}", &self.target)
                            .replace("{reason}", &reason);
                        return self.fail(reason);
                    }
                    return AttemptOutcome::Pending;
                }
            }
        }
    }

    /// Stops the attempt and whatever it opened. Idempotent.
    pub fn cancel(&mut self) {
        match std::mem::replace(&mut self.stage, Stage::Done) {
            Stage::Chain(mut carrier) | Stage::Forward(mut carrier, _) => carrier.close(),
            Stage::Telnet(mut session, carrier) => {
                session.close();
                if let Some(mut carrier) = carrier {
                    carrier.close();
                }
            }
            Stage::Done => {}
        }
    }
}

impl Drop for TelnetAttempt {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The hosts and the target a Telnet record's jump chain is dialled with.
///
/// The record lists the SSH hosts in the order they are visited. The last one is
/// the chain's target, and the ones before it become that target's own jump list
/// for this attempt only: a copy is dialled, the saved host is not changed. Each
/// hop keeps its own saved jumps, exactly as an SSH connection through it would.
///
/// # Errors
///
/// Returns `None` when the record has no jump hosts or one of them is not saved.
#[must_use]
pub fn jump_chain(
    config: &TelnetConfig,
    saved: &[HostConfig],
) -> Option<(Vec<HostConfig>, HostId)> {
    let (last, before) = config.jumps().split_last()?;
    if config
        .jumps()
        .iter()
        .any(|id| !saved.iter().any(|host| host.id() == *id))
    {
        return None;
    }
    let hosts = saved
        .iter()
        .map(|host| {
            if host.id() == *last {
                let mut copy = host.clone();
                copy.set_jumps(before.iter().copied());
                copy
            } else {
                host.clone()
            }
        })
        .collect();
    Some((hosts, *last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_direct_connection_is_unencrypted_and_a_jumped_one_is_carried_by_ssh() {
        let mut config = TelnetConfig::new("switch", "10.0.0.1").expect("telnet");
        assert!(!encrypted_route(&config));
        assert_eq!(endpoint_label(&config), "10.0.0.1:23");
        let jump = HostConfig::new("bastion", "203.0.113.5", 22, "ops").expect("host");
        config.set_jumps([jump.id()]);
        assert!(encrypted_route(&config));
    }

    #[test]
    fn the_jump_chain_targets_the_last_hop_with_the_earlier_ones_before_it() {
        let first = HostConfig::new("edge", "203.0.113.5", 22, "ops").expect("host");
        let second = HostConfig::new("core", "10.0.0.5", 22, "ops").expect("host");
        let mut config = TelnetConfig::new("switch", "10.0.0.1").expect("telnet");
        config.set_jumps([first.id(), second.id()]);
        let saved = vec![first.clone(), second.clone()];
        let (hosts, target) = jump_chain(&config, &saved).expect("a chain");
        assert_eq!(target, second.id());
        let dialled = hosts
            .iter()
            .find(|host| host.id() == second.id())
            .expect("the last hop");
        assert_eq!(dialled.jumps(), [first.id()]);
        assert!(saved[1].jumps().is_empty(), "the saved host is not changed");

        let missing = HostConfig::new("gone", "10.0.0.9", 22, "ops").expect("host");
        config.set_jumps([first.id(), missing.id()]);
        assert!(jump_chain(&config, &saved).is_none());
        config.set_jumps(Vec::new());
        assert!(jump_chain(&config, &saved).is_none());
    }
}
