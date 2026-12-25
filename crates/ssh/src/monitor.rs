//! Read-only SSH resource, process, and container (Docker/Podman) probing (R1, R2).
//!
//! Every probe runs over [`SharedSshTransport::exec_bounded`] on an independent
//! non-interactive SSH `exec` channel without writing files to the remote host or
//! installing dependencies. The transport-agnostic domain types, parsers, and command
//! builders live in [`shellune_core::monitor`] and are re-exported here so existing
//! callers keep their `shellune_ssh::monitor` paths.

use std::collections::HashMap;
use std::time::Duration;

pub use shellune_core::monitor::*;

use crate::session::SharedSshTransport;
use crate::transport::Cancel;

/// Runs [`RESOURCE_PROBE_COMMAND`] over `transport` and parses the resulting sample.
///
/// # Errors
///
/// Returns [`MonitorError`] on SSH transport failure, timeout, cancellation, or unsupported
/// remote environment.
pub async fn probe_resources(
    transport: &SharedSshTransport,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<RawResourceSample, MonitorError> {
    let output = run_bounded(
        transport,
        RESOURCE_PROBE_COMMAND,
        timeout,
        DEFAULT_RESOURCE_MAX_BYTES,
        cancel,
    )
    .await?;
    let captured_at_ms = now_unix_ms();
    parse_resource_sample(&output.stdout_lossy(), captured_at_ms)
}

/// Runs [`RESOURCE_PROBE_COMMAND`] over `transport` and parses aggregate resources together
/// with isolated per-core CPU and block-device disk I/O counters (R9).
///
/// # Errors
///
/// Returns [`MonitorError`] on SSH transport failure, timeout, cancellation, or unsupported
/// remote environment.
pub async fn probe_resources_extended(
    transport: &SharedSshTransport,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<ExtendedResourceSample, MonitorError> {
    let output = run_bounded(
        transport,
        RESOURCE_PROBE_COMMAND,
        timeout,
        DEFAULT_RESOURCE_MAX_BYTES,
        cancel,
    )
    .await?;
    let captured_at_ms = now_unix_ms();
    parse_extended_resource_sample(&output.stdout_lossy(), captured_at_ms)
}

/// Runs [`PORTS_PROBE_COMMAND`] over `transport` and returns listening ports/connections
/// wrapped in [`MonitorModuleStatus`] so missing tools degrade only this module (R9).
///
/// # Errors
///
/// Returns [`MonitorError::Exec`] on SSH transport loss, timeout, or cancellation.
pub async fn probe_ports(
    transport: &SharedSshTransport,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<MonitorModuleStatus<Vec<NetworkPortEntry>>, MonitorError> {
    let output = run_bounded(
        transport,
        PORTS_PROBE_COMMAND,
        timeout,
        DEFAULT_PORTS_MAX_BYTES,
        cancel,
    )
    .await?;
    Ok(parse_ports_probe_output_with_stderr(
        &output.stdout_lossy(),
        &output.stderr_lossy(),
    ))
}

/// Runs [`SERVICES_PROBE_COMMAND`] over `transport` and returns system services wrapped in
/// [`MonitorModuleStatus`] so non-systemd hosts degrade cleanly (R9).
///
/// # Errors
///
/// Returns [`MonitorError::Exec`] on SSH transport loss, timeout, or cancellation.
pub async fn probe_services(
    transport: &SharedSshTransport,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<MonitorModuleStatus<SystemServiceOverview>, MonitorError> {
    let output = run_bounded(
        transport,
        SERVICES_PROBE_COMMAND,
        timeout,
        DEFAULT_SERVICES_MAX_BYTES,
        cancel,
    )
    .await?;
    Ok(parse_services_probe_output(
        &output.stdout_lossy(),
        &output.stderr_lossy(),
    ))
}

/// Executes a confirmed systemd lifecycle action (`Start`/`Stop`/`Restart`/`Reload`) on the
/// remote host via `service_action_command` (validating and single-quoting the unit name) (R8).
///
/// Separate from [`SERVICES_PROBE_COMMAND`], which remains strictly read-only.
///
/// # Errors
///
/// Returns [`MonitorError`] on validation, transport, permission, or command failure.
pub async fn run_service_action(
    transport: &SharedSshTransport,
    unit: &str,
    action: ServiceAction,
    privilege: ServicePrivilege,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<(), MonitorError> {
    let command = service_action_command(unit, action, privilege)?;
    let output = run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_ACTION_MAX_BYTES,
        cancel,
    )
    .await?;
    if output.succeeded() {
        Ok(())
    } else {
        Err(classify_service_action_error(
            ServiceManagerKind::Systemd,
            action,
            unit,
            privilege,
            &output.stderr_lossy(),
            &output.stdout_lossy(),
        ))
    }
}

/// Runs [`PROCESS_PROBE_COMMAND`] over `transport` and returns the parsed process list.
///
/// # Errors
///
/// Returns [`MonitorError`] on transport, timeout, cancellation, or unsupported `ps` errors.
pub async fn probe_processes(
    transport: &SharedSshTransport,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<Vec<ProcessEntry>, MonitorError> {
    let output = run_bounded(
        transport,
        PROCESS_PROBE_COMMAND,
        timeout,
        DEFAULT_PROCESS_MAX_BYTES,
        cancel,
    )
    .await?;
    parse_processes(&output.stdout_lossy())
}

/// Sends `signal` to `pid` on the remote host via a non-interactive `kill` command.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `pid == 0`, [`MonitorError::Exec`] on
/// transport failure, or [`MonitorError::CommandFailed`] when `kill` exits non-zero.
pub async fn send_process_signal(
    transport: &SharedSshTransport,
    pid: u32,
    signal: ProcessSignal,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<(), MonitorError> {
    let command = process_signal_command(pid, signal)?;
    let output = run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_ACTION_MAX_BYTES,
        cancel,
    )
    .await?;
    if output.succeeded() {
        Ok(())
    } else {
        let detail = sanitize_diagnostic(&output.stderr_lossy(), &output.stdout_lossy());
        Err(MonitorError::CommandFailed {
            detail: if detail.is_empty() {
                format!(
                    "kill -{} {pid} exited with status {:?}",
                    signal.name(),
                    output.exit_status
                )
            } else {
                detail
            },
        })
    }
}

/// Runs [`container_overview_command`] over `transport` and parses the overview snapshot.
///
/// # Errors
///
/// Returns [`MonitorError`] on SSH failure, missing engine, permission error, or stopped daemon.
pub async fn probe_containers(
    transport: &SharedSshTransport,
    preference: ContainerEnginePreference,
    privilege: ContainerPrivilege,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<ContainerOverview, MonitorError> {
    let command = container_overview_command(preference, privilege);
    let output = run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_CONTAINER_MAX_BYTES,
        cancel,
    )
    .await?;
    parse_container_overview_with_stderr(
        &output.stdout_lossy(),
        &output.stderr_lossy(),
        preference,
        privilege,
    )
}

/// Executes a container lifecycle action (`Start`/`Stop`/`Restart`/`ForceStop`/`Remove`).
///
/// # Errors
///
/// Returns [`MonitorError`] on validation, transport, permission, or command failure.
pub async fn run_container_action(
    transport: &SharedSshTransport,
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    action: ContainerAction,
    container_id: &str,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<(), MonitorError> {
    let command = container_action_command(engine, privilege, action, container_id)?;
    let output = run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_ACTION_MAX_BYTES,
        cancel,
    )
    .await?;
    if output.succeeded() {
        Ok(())
    } else {
        let raw = format!("{}\n{}", output.stderr_lossy(), output.stdout_lossy());
        Err(classify_container_error(engine, privilege, &raw))
    }
}

/// Executes a container image removal (`rmi`).
///
/// # Errors
///
/// Returns [`MonitorError`] on validation, transport, permission, or command failure.
pub async fn remove_container_image(
    transport: &SharedSshTransport,
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    image_id: &str,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<(), MonitorError> {
    let command = image_remove_command(engine, privilege, image_id)?;
    let output = run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_ACTION_MAX_BYTES,
        cancel,
    )
    .await?;
    if output.succeeded() {
        Ok(())
    } else {
        let raw = format!("{}\n{}", output.stderr_lossy(), output.stdout_lossy());
        Err(classify_container_error(engine, privilege, &raw))
    }
}

/// Probes live container stats (`stats --no-stream`) with isolated [`MonitorModuleStatus`]
/// degradation (R9).
///
/// # Errors
///
/// Propagates [`MonitorError::Exec`] only when cancelled or the SSH connection is lost;
/// command failures, permissions, or timeouts degrade to [`MonitorModuleStatus`].
pub async fn probe_container_stats(
    transport: &SharedSshTransport,
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<MonitorModuleStatus<Vec<ContainerLiveStats>>, MonitorError> {
    let command = container_stats_command(engine, privilege);
    match run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_CONTAINER_STATS_MAX_BYTES,
        cancel,
    )
    .await
    {
        Ok(output) => Ok(classify_container_stats_output(
            engine,
            privilege,
            output.succeeded(),
            &output.stdout_lossy(),
            &output.stderr_lossy(),
        )),
        Err(MonitorError::Exec(error @ (ExecError::Cancelled | ExecError::ConnectionLost(_)))) => {
            Err(MonitorError::Exec(error))
        }
        Err(error) => Ok(MonitorModuleStatus::from_monitor_error(&error)),
    }
}

/// Probes container mount summaries (`inspect --format ...`) with isolated
/// [`MonitorModuleStatus`] degradation (R9).
///
/// # Errors
///
/// Propagates [`MonitorError::Exec`] only when cancelled or the SSH connection is lost;
/// validation/command failures or timeouts degrade to [`MonitorModuleStatus`].
pub async fn probe_container_mounts(
    transport: &SharedSshTransport,
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    container_ids: &[&str],
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<MonitorModuleStatus<HashMap<String, Vec<ContainerMountSummary>>>, MonitorError> {
    if container_ids.is_empty() {
        return Ok(MonitorModuleStatus::Available(HashMap::new()));
    }
    let command = match container_inspect_mounts_command(engine, privilege, container_ids) {
        Ok(cmd) => cmd,
        Err(error) => return Ok(MonitorModuleStatus::from_monitor_error(&error)),
    };
    match run_bounded(
        transport,
        &command,
        timeout,
        DEFAULT_CONTAINER_STATS_MAX_BYTES,
        cancel,
    )
    .await
    {
        Ok(output) => Ok(classify_container_mounts_output(
            engine,
            privilege,
            output.succeeded(),
            &output.stdout_lossy(),
            &output.stderr_lossy(),
        )),
        Err(MonitorError::Exec(error @ (ExecError::Cancelled | ExecError::ConnectionLost(_)))) => {
            Err(MonitorError::Exec(error))
        }
        Err(error) => Ok(MonitorModuleStatus::from_monitor_error(&error)),
    }
}

/// Probes optional container live stats and mount summaries sequentially over `transport`,
/// isolating failures per sub-module so neither hides the base container list (R9).
///
/// # Errors
///
/// Propagates [`MonitorError::Exec`] only when cancelled or the SSH connection is lost.
pub async fn probe_container_runtime_details(
    transport: &SharedSshTransport,
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    container_ids: &[&str],
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Result<ContainerRuntimeDetails, MonitorError> {
    let stats = probe_container_stats(transport, engine, privilege, timeout, cancel).await?;
    let mounts =
        probe_container_mounts(transport, engine, privilege, container_ids, timeout, cancel)
            .await?;
    Ok(ContainerRuntimeDetails { stats, mounts })
}

fn classify_container_stats_output(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    succeeded: bool,
    stdout: &str,
    stderr: &str,
) -> MonitorModuleStatus<Vec<ContainerLiveStats>> {
    if !succeeded {
        let raw = format!("{stderr}\n{stdout}");
        let err = classify_container_error(engine, privilege, &raw);
        return MonitorModuleStatus::from_monitor_error(&err);
    }
    match parse_container_stats(stdout) {
        Ok(stats) => MonitorModuleStatus::Available(stats),
        Err(error) => MonitorModuleStatus::from_monitor_error(&error),
    }
}

fn classify_container_mounts_output(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    succeeded: bool,
    stdout: &str,
    stderr: &str,
) -> MonitorModuleStatus<HashMap<String, Vec<ContainerMountSummary>>> {
    if !succeeded {
        let raw = format!("{stderr}\n{stdout}");
        let err = classify_container_error(engine, privilege, &raw);
        return MonitorModuleStatus::from_monitor_error(&err);
    }
    match parse_container_mounts(stdout) {
        Ok(mounts) => MonitorModuleStatus::Available(mounts),
        Err(error) => MonitorModuleStatus::from_monitor_error(&error),
    }
}

async fn run_bounded(
    transport: &SharedSshTransport,
    command: &str,
    timeout: Duration,
    max_bytes: usize,
    cancel: Option<&Cancel>,
) -> Result<crate::session::ExecOutput, MonitorError> {
    match cancel {
        Some(cancel) => transport
            .exec_bounded_cancellable(command, None, timeout, max_bytes, cancel)
            .await
            .map_err(MonitorError::Exec),
        None => transport
            .exec_bounded(command, None, timeout, max_bytes)
            .await
            .map_err(MonitorError::Exec),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_zero_remote_writes(label: &str, command: &str) {
        // Strip benign `/dev/null` redirections before checking for any file writes.
        let stripped = command
            .replace("2>/dev/null", "")
            .replace(">/dev/null", "")
            .replace("2>&1", "");
        assert!(
            !stripped.contains('>'),
            "{label} must not write files remotely: {command}"
        );
        for forbidden in [
            "tee ", "touch ", "mkdir ", "curl ", "wget ", "chmod ", "install ",
        ] {
            assert!(
                !stripped.contains(forbidden),
                "{label} must not invoke '{forbidden}': {command}"
            );
        }
    }

    #[test]
    fn all_ssh_monitor_probes_are_strictly_read_only_and_zero_write() {
        assert_zero_remote_writes("RESOURCE_PROBE_COMMAND", RESOURCE_PROBE_COMMAND);
        assert_zero_remote_writes("PROCESS_PROBE_COMMAND", PROCESS_PROBE_COMMAND);
        assert_zero_remote_writes("PORTS_PROBE_COMMAND", PORTS_PROBE_COMMAND);
        assert_zero_remote_writes("SERVICES_PROBE_COMMAND", SERVICES_PROBE_COMMAND);
        assert_zero_remote_writes(
            "container_overview_command",
            &container_overview_command(
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser,
            ),
        );
        let stats_cmd =
            container_stats_command(ContainerEngine::Docker, ContainerPrivilege::CurrentUser);
        assert_zero_remote_writes("container_stats_command", &stats_cmd);
        assert!(!stats_cmd.contains("sudo"));

        let mounts_cmd = container_inspect_mounts_command(
            ContainerEngine::Podman,
            ContainerPrivilege::CurrentUser,
            &["abc123def456"],
        )
        .expect("mounts cmd");
        assert_zero_remote_writes("container_inspect_mounts_command", &mounts_cmd);
        assert!(!mounts_cmd.contains("sudo"));
    }

    #[test]
    fn container_stats_and_mounts_outputs_degrade_per_module_without_hiding_overview() {
        let ok_stats = classify_container_stats_output(
            ContainerEngine::Docker,
            ContainerPrivilege::CurrentUser,
            true,
            r#"{"ID":"a1b2c3d4e5f6","Name":"web","CPUPerc":"2.50%","MemUsage":"64MiB / 1GiB","MemPerc":"6.25%","NetIO":"1.5MB / 500kB","BlockIO":"4MB / 8MB","PIDs":"12"}"#,
            "",
        );
        let stats = ok_stats.data().expect("available stats");
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].cpu_percent, Some(2.5));
        assert_eq!(stats[0].pids, Some(12));

        let perm_denied = classify_container_stats_output(
            ContainerEngine::Docker,
            ContainerPrivilege::CurrentUser,
            false,
            "",
            "permission denied while trying to connect to the Docker daemon socket",
        );
        assert!(perm_denied.is_unavailable());
        assert!(
            perm_denied
                .reason()
                .is_some_and(|r| r.contains("permission denied"))
        );

        let ok_mounts = classify_container_mounts_output(
            ContainerEngine::Docker,
            ContainerPrivilege::CurrentUser,
            true,
            "a1b2c3d4e5f6\t[{\"Type\":\"bind\",\"Source\":\"/etc/nginx\",\"Destination\":\"/etc/nginx\",\"RW\":false}]",
            "",
        );
        let mounts = ok_mounts.data().expect("available mounts");
        assert_eq!(mounts["a1b2c3d4e5f6"].len(), 1);
        assert_eq!(mounts["a1b2c3d4e5f6"][0].read_only, Some(true));

        let malformed_mounts = classify_container_mounts_output(
            ContainerEngine::Docker,
            ContainerPrivilege::CurrentUser,
            true,
            "a1b2c3d4e5f6\t{broken",
            "",
        );
        assert!(matches!(
            malformed_mounts,
            MonitorModuleStatus::Error { .. }
        ));
    }
}
