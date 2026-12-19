//! A reboot is successful only after a new SSH login returns a different boot ID.
use super::*;
use std::time::Instant;
use uuid::Uuid;

const READ_BOOT: &str = "cat /proc/sys/kernel/random/boot_id";
const WAIT: Duration = Duration::from_secs(600);
const BACKOFF: Duration = Duration::from_secs(3);

fn boot_id(transport: &mut dyn HostTransport, control: &HostControl) -> Result<Uuid, StepFailure> {
    let mut bytes = Vec::new();
    let exit = transport.exec(READ_BOOT, control, &mut |stream, chunk| {
        if stream == OutputStream::Stdout {
            bytes.extend(chunk.iter().take(128_usize.saturating_sub(bytes.len())));
        }
    })?;
    if exit == Some(0)
        && bytes.len() < 128
        && let Ok(text) = std::str::from_utf8(&bytes)
        && let Ok(id) = Uuid::parse_str(text.trim())
        && !id.is_nil()
    {
        return Ok(id);
    }
    Err(StepFailure::Failed("Cannot read Linux boot ID".into()))
}

pub(super) fn run(
    transport: &mut dyn HostTransport,
    control: &HostControl,
    step: u32,
    operation: MaintenanceStep,
    resume: Option<Uuid>,
    output: &mut dyn FnMut(OutputStream, &[u8]),
) -> Result<Option<u32>, StepFailure> {
    let mut bounded = control.clone();
    bounded.deadline = Some(Instant::now() + WAIT);
    let old = if let Some(previous) = resume {
        previous
    } else {
        let previous = boot_id(transport, &bounded)?;
        if bounded.is_cancelled() {
            return Err(StepFailure::Cancelled);
        }
        // A lost reply cannot tell us whether the kernel received the request.
        // Never issue a second reboot to resolve that uncertainty.
        match transport.exec(&operation.command(), &bounded, output) {
            Ok(Some(42)) if operation == MaintenanceStep::RebootIfNeeded => return Ok(Some(0)),
            Ok(Some(code)) if code != 0 => return Ok(Some(code)),
            Err(StepFailure::Cancelled) => {
                control.control.emit(BatchEventKind::RebootWaiting {
                    host: control.host,
                    step,
                    boot_id: previous,
                });
                return Err(StepFailure::Cancelled);
            }
            Ok(_) | Err(StepFailure::Failed(_)) => {}
        }
        previous
    };
    control.control.emit(BatchEventKind::RebootWaiting {
        host: control.host,
        step,
        boot_id: old,
    });
    output(
        OutputStream::Stdout,
        b"Waiting for SSH and a new Linux boot ID (10 min)...\n",
    );
    loop {
        transport.disconnect();
        if bounded.is_cancelled() {
            return Err(StepFailure::Cancelled);
        }
        if bounded.expired() {
            return Err(StepFailure::Failed(
                "Reboot not verified within 10 minutes. Retry to check again without rebooting."
                    .into(),
            ));
        }
        match transport.connect(&bounded) {
            Ok(()) => match boot_id(transport, &bounded) {
                Ok(id) if id != old => {
                    output(
                        OutputStream::Stdout,
                        b"New boot ID verified. SSH is ready.\n",
                    );
                    control.control.emit(BatchEventKind::HostState {
                        host: control.host,
                        state: HostState::Running,
                    });
                    return Ok(Some(0));
                }
                Err(StepFailure::Cancelled) => return Err(StepFailure::Cancelled),
                _ => {}
            },
            Err(_) if bounded.is_cancelled() => return Err(StepFailure::Cancelled),
            Err(error) if !transport.transient_failure() => return Err(StepFailure::Failed(error)),
            Err(_) => {}
        }
        let next = Instant::now() + BACKOFF;
        while Instant::now() < next && !bounded.is_cancelled() && !bounded.expired() {
            std::thread::sleep(CANCEL_POLL);
        }
    }
}

#[cfg(test)]
mod tests;
