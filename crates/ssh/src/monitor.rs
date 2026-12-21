//! Read-only SSH resource, process, and container (Docker/Podman) probing (R1, R2).
//!
//! Every probe runs over [`SharedSshTransport::exec_bounded`] on an independent
//! non-interactive SSH `exec` channel without writing files to the remote host or
//! installing dependencies. The transport-agnostic domain types, parsers, and command
//! builders live in [`shellune_core::monitor`] and are re-exported here so existing
//! callers keep their `shellune_ssh::monitor` paths.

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
