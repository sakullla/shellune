//! Exercise the actual scheduler and recovery log without rebooting a machine.
use super::*;
use shellune_core::MaintenanceStep as Op;

const ORIGINAL: &str = "7506d460-ae57-4257-aac4-991029c12932";
const NEW: &str = "daba7786-c7fb-46a1-be62-136ea615c41b";

#[derive(Clone, Default)]
struct Machine {
    commands: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    changed_key: bool,
    same_boot: bool,
    incompatible: bool,
    offline_once: bool,
}

impl Machine {
    fn count(&self, command: &str) -> usize {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.as_str() == command)
            .count()
    }
    fn start(&self, task: BatchTask) -> (BatchRunner, BatchRun) {
        let confirmed = task.confirm(100).unwrap();
        let run = BatchRun::planned(&confirmed, BatchRunId::new(), 101);
        let runner = BatchRunner::start(
            confirmed,
            Arc::new(self.clone()),
            RunnerOptions { concurrency: 1 },
        );
        (runner, run)
    }
}

impl TransportFactory for Machine {
    fn open(&self, _: &BatchTarget) -> Result<Box<dyn HostTransport>, String> {
        Ok(Box::new(self.clone()))
    }
}
impl HostTransport for Machine {
    fn connect(&mut self, control: &HostControl) -> Result<(), String> {
        let attempt = self.connections.fetch_add(1, Ordering::SeqCst);
        if attempt == 1 && self.offline_once {
            return Err("offline".into());
        }
        if attempt > 0
            && self.changed_key
            && control.ask(TrustQuestion::ChangedKey {
                label: "host:22".into(),
                previous: "SHA256:old".into(),
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:new".into(),
            }) != Some(true)
        {
            return Err("rejected".into());
        }
        Ok(())
    }
    fn transient_failure(&self) -> bool {
        self.offline_once && self.connections.load(Ordering::SeqCst) == 2
    }
    fn exec(
        &mut self,
        command: &str,
        _: &HostControl,
        out: &mut dyn FnMut(OutputStream, &[u8]),
    ) -> Result<Option<u32>, StepFailure> {
        self.commands.lock().unwrap().push(command.into());
        if command == "cat /proc/sys/kernel/random/boot_id" {
            let id = if self.same_boot || self.count(&Op::Reboot.command()) == 0 {
                ORIGINAL
            } else {
                NEW
            };
            out(OutputStream::Stdout, id.as_bytes());
        } else if command == Op::Reboot.command() {
            // The SSH channel closes before the exit status arrives.
            return Ok(None);
        } else if command == Op::RebootIfNeeded.command() {
            return Ok(Some(42));
        } else if self.incompatible && Some(command) == Op::RebootIfNeeded.reboot_check() {
            return Ok(Some(1));
        }
        Ok(Some(0))
    }
    fn disconnect(&mut self) {}
}

fn update(hosts: &[HostConfig], reboot: Op) -> BatchTask {
    let mut task = BatchTask::new(
        [Op::Inspect, Op::Upgrade, reboot, Op::Verify]
            .into_iter()
            .map(BatchStep::maintenance)
            .collect(),
        hosts.iter().map(target).collect(),
        1,
    )
    .unwrap();
    task.set_failure_policy(FailurePolicy::StopAfterFailure);
    task
}

fn wait_for_key(runner: &mut BatchRunner, events: &mut Vec<BatchEvent>) {
    assert!(wait_for(runner, events, |events| position_of(
        events,
        |kind| matches!(
            kind,
            BatchEventKind::TrustPending {
                previous: Some(_),
                ..
            }
        )
    )
    .is_some()
        || has_state(events, RunState::Failed)));
    assert!(!has_state(events, RunState::Failed), "{events:?}");
}

#[test]
fn rejecting_a_changed_key_stops_the_rollout_and_retry_only_verifies_the_reboot() {
    let machine = Machine {
        changed_key: true,
        ..Default::default()
    };
    let nodes = [host("first"), host("second")];
    let first = nodes[0].id();
    let (mut runner, mut run) = machine.start(update(&nodes, Op::Reboot));
    let mut events = Vec::new();
    wait_for_key(&mut runner, &mut events);
    assert_eq!(machine.connections.load(Ordering::SeqCst), 2);
    assert!(!runner.answer_trust(first, true));
    assert!(!runner.confirm_changed_key(first, "host:22", "SHA256:other"));
    assert!(!runner.confirm_changed_key(first, "other:22", "SHA256:new"));
    assert!(runner.answer_trust(first, false));
    events.extend(runner.join());
    fold(&mut run, &events);
    assert_eq!(run.state(), RunState::Failed);
    assert_eq!(run.host(nodes[1].id()).unwrap().state(), HostState::Skipped);
    assert_eq!(machine.count(&Op::Verify.command()), 0);
    let root = scratch("batch-reboot-checkpoint");
    let store = BatchStore::at(&root);
    store.save_run(&run).unwrap();
    let restored = store.load_run(run.id()).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    let retry = BatchTask::retry_after(&restored).unwrap();
    assert_eq!(
        retry.targets()[0].resume_boot().unwrap().to_string(),
        ORIGINAL
    );
    assert_eq!(retry.targets()[0].starts_at(), 2);
    // Restrict the retry to the first host, as in the editor.
    let one = BatchTask::new(retry.steps().to_vec(), vec![retry.targets()[0].clone()], 1).unwrap();
    let (mut runner, mut run) = machine.start(one);
    let mut events = Vec::new();
    wait_for_key(&mut runner, &mut events);
    assert!(runner.confirm_changed_key(first, "host:22", "SHA256:new"));
    events.extend(runner.join());
    fold(&mut run, &events);
    assert_eq!(run.state(), RunState::Completed);
    assert_eq!(machine.count(&Op::Upgrade.command()), 1);
    assert_eq!(machine.count(&Op::Reboot.command()), 1);
    assert_eq!(machine.count(&Op::Verify.command()), 1);
    assert_eq!(machine.connections.load(Ordering::SeqCst), 3);
}

#[test]
fn a_successful_login_with_the_old_boot_id_is_still_cancellable() {
    let machine = Machine {
        same_boot: true,
        ..Default::default()
    };
    let (mut runner, mut run) = machine.start(update(&[host("one")], Op::Reboot));
    let mut events = Vec::new();
    assert!(wait_for(&mut runner, &mut events, |_| machine
        .count("cat /proc/sys/kernel/random/boot_id")
        >= 2));
    runner.cancel();
    events.extend(runner.join());
    fold(&mut run, &events);
    assert_eq!(run.state(), RunState::Cancelled);
    assert_eq!(machine.count(&Op::Verify.command()), 0);
    assert!(
        BatchTask::retry_after(&run).unwrap().targets()[0]
            .resume_boot()
            .is_some()
    );
}

#[test]
fn network_outage_during_reboot_is_retried_before_health_checks() {
    let machine = Machine {
        offline_once: true,
        ..Default::default()
    };
    let (runner, mut run) = machine.start(update(&[host("one")], Op::Reboot));
    fold(&mut run, &runner.join());
    assert_eq!(run.state(), RunState::Completed);
    assert_eq!(machine.connections.load(Ordering::SeqCst), 3);
    assert_eq!(machine.count(&Op::Reboot.command()), 1);
    assert_eq!(machine.count(&Op::Verify.command()), 1);
}

#[test]
fn conditional_reboot_checks_support_before_upgrading_and_skips_an_unneeded_reboot() {
    for incompatible in [false, true] {
        let machine = Machine {
            incompatible,
            ..Default::default()
        };
        let (runner, mut run) = machine.start(update(&[host("one")], Op::RebootIfNeeded));
        fold(&mut run, &runner.join());
        assert_eq!(
            run.state(),
            if incompatible {
                RunState::Failed
            } else {
                RunState::Completed
            }
        );
        assert_eq!(machine.connections.load(Ordering::SeqCst), 1);
        assert_eq!(
            machine.count(&Op::Upgrade.command()),
            usize::from(!incompatible)
        );
        assert_eq!(
            machine.count(&Op::Verify.command()),
            usize::from(!incompatible)
        );
    }
}

#[test]
fn real_ssh_requires_the_reviewed_key_before_authenticating_again() {
    if !Harness::is_available() {
        eprintln!("SKIPPED no disposable OpenSSH server");
        return;
    }
    let server = fixture::server_or_panic("batch-key");
    let remote = HostConfig::new("changed", "127.0.0.1", server.port(), server.user()).unwrap();
    let id = remote.id();
    let routes = Arc::new(SshRoutes::new());
    let route = || HostRoute::Chain {
        hosts: vec![remote.clone()],
        target: id,
        auth: vec![shellune_ssh::HopAuth::new(
            id,
            AuthMethod::password(server.password()),
            KnownHostKey::Trusted {
                fingerprint: "SHA256:old".to_string(),
            },
        )],
    };
    routes.insert(route());
    let confirmed = task(&["printf verified"], &[&remote], 1)
        .confirm(100)
        .unwrap();
    let mut run = BatchRun::planned(&confirmed, BatchRunId::new(), 101);
    let mut runner = BatchRunner::start(
        confirmed,
        Arc::new(SshTransports::new(routes.clone())),
        RunnerOptions::default(),
    );
    let mut events = Vec::new();
    wait_for_key(&mut runner, &mut events);
    let (label, key) = events
        .iter()
        .find_map(|event| match event.kind() {
            BatchEventKind::TrustPending {
                label,
                fingerprint,
                previous: Some(old),
                ..
            } => {
                assert_eq!(old, "SHA256:old");
                Some((label, fingerprint))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(*key, server.host_key_fingerprint());
    assert!(!step_started(&events, id, 0));
    routes.insert(route());
    assert!(runner.confirm_changed_key(id, label, key));
    assert!(wait_for(&mut runner, &mut events, |events| has_state(
        events,
        RunState::Completed
    ) || has_state(
        events,
        RunState::Failed
    )));
    events.extend(runner.join());
    fold(&mut run, &events);
    assert_eq!(run.state(), RunState::Completed, "{events:?}");
}

#[cfg(unix)]
#[test]
fn package_steps_propagate_errors_and_run_without_interactive_prompts() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = scratch("package-doubles");
    std::fs::create_dir_all(&root).unwrap();
    // Only the shell and these doubles are reachable. No real package manager,
    // privilege helper, or reboot command is present in PATH.
    symlink("/bin/sh", root.join("sh")).unwrap();
    let stub = |name: &str, body: &str| {
        let path = root.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    stub("id", "echo 1000");
    stub(
        "sudo",
        r#"test "$1" = -n || exit 1
shift
exec "$@""#,
    );
    let run = |op: Op, rc: &str| {
        std::process::Command::new("/bin/sh")
            .env_clear()
            .env("PATH", &root)
            .env("RESULT", rc)
            .args(["-c", &op.command()])
            .output()
            .unwrap()
    };
    stub(
        "apt-get",
        r#"echo "$DEBIAN_FRONTEND $*"
case "$*" in *update) exit "$RESULT";; esac"#,
    );
    let success = run(Op::Upgrade, "0");
    assert!(success.status.success());
    let output = String::from_utf8(success.stdout).unwrap();
    assert!(output.contains("noninteractive -y --no-remove"));
    let failed = run(Op::Upgrade, "9");
    assert_eq!(failed.status.code(), Some(9));
    assert!(
        !String::from_utf8(failed.stdout)
            .unwrap()
            .contains("upgrade")
    );
    std::fs::remove_file(root.join("apt-get")).unwrap();
    stub(
        "dnf",
        r#"echo "$*"
exit "$RESULT""#,
    );
    assert!(run(Op::Preview, "100").status.success());
    assert!(!run(Op::Preview, "1").status.success());
    assert_eq!(run(Op::Upgrade, "0").stdout, b"-y upgrade --refresh\n");
    assert!(!run(Op::Verify, "1").status.success());
    std::fs::remove_dir_all(root).unwrap();
}
