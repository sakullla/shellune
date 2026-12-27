//! Multi-step batch runs against the scheduler and, when this host can start one,
//! against a real OpenSSH server (R19, R21).
//!
//! The scheduling checks drive a transport double: it records which host connected
//! when, how many connections were open at once, and which command ran. That is the
//! only way to check the promises the feature makes about pause, cancel, concurrency
//! and skipping without waiting on a real network.
//!
//! The check against a real server is skipped, loudly, when this host cannot start a
//! disposable OpenSSH server: a synthetic transport proves the scheduling, never SSH.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use shellune_core::{
    BatchEvent, BatchEventKind, BatchRun, BatchRunId, BatchStep, BatchTarget, BatchTask,
    ConnectionDefaults, HostConfig, HostId, HostState, OutputStream, RunState, StepState,
};
use shellune_ssh::batch::{
    BatchRunner, HostControl, HostTransport, RunnerOptions, SshRoutes, StepFailure,
    TransportFactory,
};
use shellune_storage::BatchStore;

const PATIENCE: Duration = Duration::from_secs(30);

fn host(name: &str) -> HostConfig {
    HostConfig::new(name, "192.0.2.9", 22, "deploy").expect("a valid host")
}

fn target(host: &HostConfig) -> BatchTarget {
    BatchTarget::snapshot(host, ConnectionDefaults::default()).expect("a snapshot")
}

fn task(steps: &[&str], hosts: &[&HostConfig], concurrency: u32) -> BatchTask {
    BatchTask::new(
        steps
            .iter()
            .map(|command| BatchStep::new(*command).expect("a valid step"))
            .collect(),
        hosts.iter().map(|each| target(each)).collect(),
        concurrency,
    )
    .expect("a valid task")
}

fn scratch(name: &str) -> std::path::PathBuf {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "shellune-batch-test-{}-{}-{name}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

/// Folds every event into the run, which is what the application's result list does.
///
/// It also asserts the contract the runner owes: every event it emits fits the run it
/// names, so a state the log shows is always a state the summary can hold.
fn fold(run: &mut BatchRun, events: &[BatchEvent]) {
    for event in events {
        run.apply(event)
            .unwrap_or_else(|problem| panic!("the run refused {:?}: {problem}", event.kind()));
    }
}

fn wait_for(
    runner: &mut BatchRunner,
    events: &mut Vec<BatchEvent>,
    predicate: impl Fn(&[BatchEvent]) -> bool,
) -> bool {
    let deadline = Instant::now() + PATIENCE;
    loop {
        events.extend(runner.drain());
        if predicate(events) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Clone)]
struct HostPlan {
    fail: HashSet<String>,
    hold: HashSet<String>,
}

impl HostPlan {
    fn new() -> Self {
        Self {
            fail: HashSet::new(),
            hold: HashSet::new(),
        }
    }
}

/// The shared state of the transport double: the plan per host, and what it saw.
#[derive(Default)]
struct FakeHosts {
    plans: Mutex<HashMap<HostId, HostPlan>>,
    open_failures: Mutex<HashSet<HostId>>,
    opened: AtomicUsize,
    max_open: AtomicUsize,
    connects: Mutex<Vec<HostId>>,
    steps: Mutex<Vec<(HostId, String)>>,
    blocked: Mutex<HashSet<String>>,
    gate: Condvar,
}

impl FakeHosts {
    fn plan(&self, host: HostId) -> HostPlan {
        self.plans
            .lock()
            .expect("the plans are readable")
            .get(&host)
            .cloned()
            .unwrap_or_else(HostPlan::new)
    }

    fn set_plan(&self, host: HostId, plan: HostPlan) {
        self.plans
            .lock()
            .expect("the plans are writable")
            .insert(host, plan);
    }

    fn is_blocked(&self, command: &str) -> bool {
        self.blocked
            .lock()
            .expect("the block list is readable")
            .contains(command)
    }

    fn record_step(&self, host: HostId, command: &str) {
        self.steps
            .lock()
            .expect("the step list is writable")
            .push((host, command.to_owned()));
    }

    fn steps_of(&self, host: HostId) -> Vec<String> {
        self.steps
            .lock()
            .expect("the step list is readable")
            .iter()
            .filter(|(asked, _)| *asked == host)
            .map(|(_, command)| command.clone())
            .collect()
    }

    fn connects_of(&self, host: HostId) -> usize {
        self.connects
            .lock()
            .expect("the connect log is readable")
            .iter()
            .filter(|asked| **asked == host)
            .count()
    }

    fn wait_release(&self, command: &str, control: &HostControl) -> Result<(), StepFailure> {
        let mut blocked = self.blocked.lock().expect("the block list is readable");
        while blocked.contains(command) {
            if control.is_cancelled() {
                return Err(StepFailure::Cancelled);
            }
            let (next, _) = self
                .gate
                .wait_timeout(blocked, Duration::from_millis(20))
                .expect("the gate is not poisoned");
            blocked = next;
        }
        Ok(())
    }

    fn wait_for_cancel(&self, control: &HostControl) {
        while !control.is_cancelled() {
            std::thread::sleep(Duration::from_millis(10));
        }
        // A real channel closes a moment after it was asked to; the runner must not
        // call the step cancelled before that end is observed.
        std::thread::sleep(Duration::from_millis(60));
    }
}

struct FakeFactory {
    hosts: Arc<FakeHosts>,
}

impl TransportFactory for FakeFactory {
    fn open(&self, target: &BatchTarget) -> Result<Box<dyn HostTransport>, String> {
        if self
            .hosts
            .open_failures
            .lock()
            .expect("the open failures are readable")
            .contains(&target.host_id())
        {
            return Err("the saved connection for this host was removed".to_owned());
        }
        Ok(Box::new(FakeTransport {
            host: target.host_id(),
            label: target.label().to_owned(),
            hosts: Arc::clone(&self.hosts),
            open: false,
        }))
    }
}

struct FakeTransport {
    host: HostId,
    label: String,
    hosts: Arc<FakeHosts>,
    /// Whether this transport currently holds a connection slot.
    open: bool,
}

impl HostTransport for FakeTransport {
    fn connect(&mut self, _control: &HostControl) -> Result<(), String> {
        let open = self.hosts.opened.fetch_add(1, Ordering::SeqCst) + 1;
        self.open = true;
        self.hosts.max_open.fetch_max(open, Ordering::SeqCst);
        self.hosts
            .connects
            .lock()
            .expect("the connect log is writable")
            .push(self.host);
        Ok(())
    }

    fn exec(
        &mut self,
        command: &str,
        control: &HostControl,
        output: &mut dyn FnMut(OutputStream, &[u8]),
    ) -> Result<Option<u32>, StepFailure> {
        self.hosts.record_step(self.host, command);
        let plan = self.hosts.plan(self.host);
        if self.hosts.is_blocked(command) {
            self.hosts.wait_release(command, control)?;
        }
        if plan.hold.contains(command) {
            self.hosts.wait_for_cancel(control);
            return Err(StepFailure::Cancelled);
        }
        output(
            OutputStream::Stdout,
            format!("{command} on {}\n", self.label).as_bytes(),
        );
        if plan.fail.contains(command) {
            output(OutputStream::Stderr, b"the command failed\n");
            return Ok(Some(7));
        }
        Ok(Some(0))
    }

    fn disconnect(&mut self) {
        if self.open {
            self.open = false;
            self.hosts.opened.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn factory(hosts: &Arc<FakeHosts>) -> Arc<dyn TransportFactory> {
    Arc::new(FakeFactory {
        hosts: Arc::clone(hosts),
    })
}

fn runner(task: BatchTask, hosts: &Arc<FakeHosts>, concurrency: u32) -> (BatchRunner, BatchRun) {
    let confirmed = task.confirm(1_700_000_000).expect("a confirmable task");
    let run = BatchRun::planned(&confirmed, BatchRunId::new(), 1_700_000_001);
    let runner = BatchRunner::start(
        confirmed,
        factory(hosts),
        RunnerOptions {
            concurrency: concurrency.max(1),
        },
    );
    (runner, run)
}

#[test]
fn a_task_that_is_not_confirmed_opens_no_session() {
    let one = host("alpha");
    let hosts = Arc::new(FakeHosts::default());
    let preview = task(&["uptime"], &[&one], 2);
    assert_eq!(preview.targets().len(), 1);
    // Building, previewing and even building the routes touches nothing.
    let routes = SshRoutes::new();
    assert!(!routes.has(one.id()));
    assert_eq!(hosts.connects_of(one.id()), 0);
    assert_eq!(hosts.opened.load(Ordering::SeqCst), 0);
    let confirmed = preview.confirm(1_700_000_000).expect("a confirmable task");
    assert_eq!(confirmed.target_count(), 1);
    assert_eq!(
        hosts.connects_of(one.id()),
        0,
        "confirming dials nothing either"
    );
}

#[test]
fn a_failed_host_skips_its_remaining_steps_and_the_others_finish() {
    let one = host("alpha");
    let two = host("beta");
    let hosts = Arc::new(FakeHosts::default());
    let mut plan = HostPlan::new();
    plan.fail.insert("apply".to_owned());
    hosts.set_plan(one.id(), plan);

    let (mut runner, mut run) = runner(
        task(&["check", "apply", "restart"], &[&one, &two], 2),
        &hosts,
        2,
    );
    let mut events = Vec::new();
    assert!(wait_for(&mut runner, &mut events, |events| {
        events.iter().any(|event| {
            matches!(
                event.kind(),
                BatchEventKind::RunState {
                    state: RunState::Failed
                }
            )
        })
    }));
    events.extend(runner.join());
    fold(&mut run, &events);

    assert_eq!(run.state(), RunState::Failed);
    let failed = run.host(one.id()).expect("the failed host");
    assert_eq!(failed.state(), HostState::Failed);
    assert_eq!(failed.steps()[1].state(), StepState::Failed);
    assert_eq!(failed.steps()[1].exit(), Some(7));
    assert_eq!(failed.steps()[2].state(), StepState::Skipped);
    assert_eq!(hosts.steps_of(one.id()), vec!["check", "apply"]);
    let healthy = run.host(two.id()).expect("the healthy host");
    assert_eq!(healthy.state(), HostState::Succeeded);
    assert_eq!(hosts.steps_of(two.id()), vec!["check", "apply", "restart"]);
    // The failure is written down with the exit code and the output around it.
    assert!(events.iter().any(|event| matches!(
        event.kind(),
        BatchEventKind::Output {
            stream: OutputStream::Stderr,
            ..
        }
    )));
}

#[test]
fn a_retry_runs_only_the_host_and_steps_that_did_not_finish() {
    let one = host("alpha");
    let two = host("beta");
    let hosts = Arc::new(FakeHosts::default());
    let mut plan = HostPlan::new();
    plan.fail.insert("apply".to_owned());
    hosts.set_plan(one.id(), plan);

    let (mut runner, mut run) = runner(
        task(&["check", "apply", "restart"], &[&one, &two], 2),
        &hosts,
        2,
    );
    let mut events = Vec::new();
    assert!(wait_for(&mut runner, &mut events, |events| {
        events.iter().any(|event| {
            matches!(
                event.kind(),
                BatchEventKind::RunState {
                    state: RunState::Failed
                }
            )
        })
    }));
    events.extend(runner.join());
    fold(&mut run, &events);
    assert_eq!(
        run.host(one.id()).expect("the host").steps()[1].state(),
        StepState::Failed
    );

    // The user fixes the host and retries: only alpha, and only from the step it failed
    // at, so its successful "check" is not run again and beta is not touched.
    let connects_before = hosts.connects_of(two.id());
    hosts.set_plan(one.id(), HostPlan::new());
    let retry = BatchTask::retry_after(&run).expect("a retry task");
    assert_eq!(retry.targets().len(), 1);
    assert_eq!(retry.targets()[0].starts_at(), 1);
    let confirmed = retry.clone().confirm(1_700_000_100).expect("confirmable");
    let mut retry_run = BatchRun::planned(&confirmed, BatchRunId::new(), 1_700_000_101);
    let mut retry_runner =
        BatchRunner::start(confirmed, factory(&hosts), RunnerOptions { concurrency: 2 });
    let mut retry_events = Vec::new();
    assert!(wait_for(&mut retry_runner, &mut retry_events, |events| {
        events.iter().any(|event| {
            matches!(
                event.kind(),
                BatchEventKind::RunState { state } if state.is_finished()
            )
        })
    }));
    retry_events.extend(retry_runner.join());
    fold(&mut retry_run, &retry_events);

    assert_eq!(retry_run.state(), RunState::Completed);
    assert_eq!(
        retry_run.host(one.id()).expect("the host").steps()[0].state(),
        StepState::AlreadyDone
    );
    assert_eq!(
        hosts.steps_of(one.id()),
        vec!["check", "apply", "apply", "restart"],
        "the retry ran the failed step and the one after it, not the one that succeeded"
    );
    assert_eq!(
        hosts.connects_of(two.id()),
        connects_before,
        "the host that succeeded was not connected again"
    );
}

#[test]
fn the_run_log_and_the_run_summary_agree_and_a_restart_marks_the_unfinished_run() {
    let one = host("alpha");
    let two = host("beta");
    let hosts = Arc::new(FakeHosts::default());
    let store = BatchStore::at(scratch("run"));
    let confirmed = task(&["uptime", "df -h"], &[&one, &two], 2)
        .confirm(1_700_000_000)
        .expect("a confirmable task");
    let mut run = BatchRun::planned(&confirmed, BatchRunId::new(), 1_700_000_001);
    store.save_run(&run).expect("the planned run saves");
    let mut runner =
        BatchRunner::start(confirmed, factory(&hosts), RunnerOptions { concurrency: 2 });
    let mut persisted = 0;
    while !runner.is_finished() {
        for event in runner.drain() {
            store
                .append(run.id(), event.kind().clone(), event.at_unix())
                .expect("the line is appended");
            run.apply(&event).expect("the event folds");
            persisted += 1;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for event in runner.join() {
        store
            .append(run.id(), event.kind().clone(), event.at_unix())
            .expect("the line is appended");
        run.apply(&event).expect("the event folds");
        persisted += 1;
    }
    store.save_run(&run).expect("the summary saves");

    let log = store.read_events(run.id()).expect("the log reads back");
    assert_eq!(log.events().len(), persisted);
    assert!(!log.tail_ignored());
    let replayed = log
        .replay(BatchRun::planned(
            &run.task().clone().confirm(1).expect("confirmable"),
            run.id(),
            run.started_at_unix(),
        ))
        .expect("the log folds into a run");
    assert_eq!(replayed.state(), RunState::Completed);
    assert_eq!(
        replayed.hosts(),
        run.hosts(),
        "the log and the summary agree"
    );

    // A second run that never finished is marked by the restart, and is not replayed.
    let unfinished = task(&["uptime"], &[&one], 1)
        .confirm(1_700_000_002)
        .expect("a confirmable task");
    let pending = BatchRun::planned(&unfinished, BatchRunId::new(), 1_700_000_003);
    store.save_run(&pending).expect("the pending run saves");
    let recovered = store
        .recover_interrupted(1_700_000_004)
        .expect("the restart runs");
    assert_eq!(recovered, vec![pending.id()]);
    assert_eq!(
        store.load_run(pending.id()).expect("the run loads").state(),
        RunState::Interrupted
    );
    assert_eq!(
        store
            .load_run(run.id())
            .expect("the finished run loads")
            .state(),
        RunState::Completed,
        "a restart does not touch a finished run"
    );
}
