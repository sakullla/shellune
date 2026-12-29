//! Localized messages for issues raised by the batch editor.

use super::*;
use shellune_core::{BatchProblem, BatchRun};

/// How many hosts and steps a task has.
pub(super) fn task_meta(ux: &UxStrings, hosts: usize, steps: usize) -> String {
    let mut template = ux.batch_library_row_meta.to_owned();
    if hosts == 1 {
        template = template.replace("{hosts} hosts", "{hosts} host");
    }
    if steps == 1 {
        template = template.replace("{steps} steps", "{steps} step");
    }
    copy::fill(
        &template,
        &[("hosts", &hosts.to_string()), ("steps", &steps.to_string())],
    )
}

/// [`task_meta`] with how many hosts run at once, for the last look before a run.
pub(super) fn run_meta(
    ux: &UxStrings,
    hosts: usize,
    steps: usize,
    concurrency: Option<u32>,
) -> String {
    let concurrency = concurrency.map_or_else(|| "–".to_owned(), |n| n.to_string());
    format!(
        "{} · {}",
        task_meta(ux, hosts, steps),
        copy::fill(ux.batch_meta_concurrency, &[("concurrency", &concurrency)])
    )
}

pub(super) fn finished_hosts(run: &BatchRun, ux: &UxStrings) -> String {
    let total = run.hosts().len();
    let text = copy::fill(
        ux.batch_history_hosts,
        &[
            ("done", &run.finished_hosts().to_string()),
            ("total", &total.to_string()),
        ],
    );
    if total == 1 {
        text.replace("1 hosts", "1 host")
    } else {
        text
    }
}

impl ShelluneView {
    pub(super) fn batch_run_label(&self, state: RunState) -> &'static str {
        match state {
            RunState::Paused => self.batch_label("Paused", "已暂停"),
            RunState::Cancelling => self.batch_label("Cancelling", "正在取消"),
            other => run_state_text(other, copy::ux()),
        }
    }

    pub(super) fn batch_failed_label(&self, failed: usize) -> String {
        let text = if failed == 1 {
            self.batch_label("{count} host failed", "{count} 台失败")
        } else {
            self.batch_label("{count} hosts failed", "{count} 台失败")
        };
        copy::fill_count(text, failed)
    }

    pub(super) fn batch_run_progress_label(&self, page: &BatchRunPage) -> String {
        let ux = copy::ux();
        let hosts = if page.is_finished() {
            finished_hosts(page.run(), ux)
        } else {
            let text = copy::fill(
                ux.batch_run_progress,
                &[
                    ("done", &page.finished_hosts().to_string()),
                    ("total", &page.total_hosts().to_string()),
                    ("running", &page.running_hosts().to_string()),
                ],
            );
            if page.total_hosts() == 1 {
                text.replace("1 hosts", "1 host")
            } else {
                text
            }
        };
        let steps = copy::fill_count(ux.batch_count_steps, page.confirmed().task().steps().len());
        format!("{hosts} · {steps}")
    }

    pub(super) fn batch_issue_label(&self, problem: &BatchProblem) -> String {
        match problem {
            BatchProblem::EmptyCommand { step } => copy::fill(
                self.batch_label(
                    "Enter a command for step {step} or remove the step.",
                    "请为第 {step} 步输入命令，或移除此步骤。",
                ),
                &[("step", &step.to_string())],
            ),
            BatchProblem::CommandTooLong { step, max } => copy::fill(
                self.batch_label(
                    "Shorten step {step} to {max} characters or fewer.",
                    "请将第 {step} 步的命令缩短至 {max} 个字符以内。",
                ),
                &[("step", &step.to_string()), ("max", &max.to_string())],
            ),
            BatchProblem::ConcurrencyOutOfRange { max, .. } => copy::fill(
                self.batch_label(
                    "Enter a whole number from 1 to {max} for concurrent hosts.",
                    "并发主机数应为 1 至 {max} 的整数。",
                ),
                &[("max", &max.to_string())],
            ),
            BatchProblem::NoTargets => copy::ux().batch_no_targets.to_owned(),
            BatchProblem::TooManyTargets { max, .. } => copy::fill(
                self.batch_label("Select up to {max} hosts.", "最多可选择 {max} 台主机。"),
                &[("max", &max.to_string())],
            ),
            BatchProblem::TooManySteps { max, .. } => copy::fill(
                self.batch_label(
                    "A task can have up to {max} steps.",
                    "每个任务最多 {max} 步。",
                ),
                &[("max", &max.to_string())],
            ),
            BatchProblem::InvalidMaintenance => self
                .batch_label(
                    "A maintenance command changed. Add the maintenance step again.",
                    "维护命令已变更，请重新添加此维护步骤。",
                )
                .to_owned(),
            _ => problem.to_string(),
        }
    }

    pub(super) fn batch_queue_ended_label(&self) -> &'static str {
        self.batch_label(
            "The previous run ended. Nothing was queued. Review the task before running it.",
            "上一任务已结束。此任务未加入队列，请核对后再执行。",
        )
    }

    pub(super) fn batch_queue_label(&self, reboot: bool) -> &'static str {
        if reboot {
            self.batch_label("Queue with reboot", "加入队列并允许重启")
        } else {
            copy::workbench_ux::workbench_ux_for(self.workspace.locale()).batch_queue_run
        }
    }
}
