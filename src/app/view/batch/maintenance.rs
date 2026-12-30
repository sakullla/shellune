//! Linux maintenance templates, final review, and per-hop key changes.
use super::*;
use shellune_core::{BatchStep, BatchTask, MaintenanceStep as Op};

impl ShelluneView {
    pub(super) fn operation_name(&self, kind: Op) -> &'static str {
        match kind {
            Op::Inspect => self.batch_label("Inspect OS, kernel and disk", "检查系统、内核和磁盘"),
            Op::Preview => self.batch_label("List available updates", "列出可用更新"),
            Op::Upgrade => {
                self.batch_label("Refresh and upgrade packages", "刷新软件源并升级软件包")
            }
            Op::Reboot => self.batch_label("Reboot and verify SSH", "重启并验证 SSH 登录"),
            Op::RebootIfNeeded => {
                self.batch_label("Reboot if requested by APT", "按需重启并验证登录")
            }
            Op::Verify => self.batch_label("Check packages and kernel", "检查软件包状态和运行内核"),
        }
    }

    pub(super) fn operation_short_name(&self, kind: Op) -> &'static str {
        match kind {
            Op::Inspect => self.batch_label("Inspect", "检查"),
            Op::Preview => self.batch_label("Preview", "预览"),
            Op::Upgrade => self.batch_label("Update", "升级"),
            Op::Reboot | Op::RebootIfNeeded => self.batch_label("Reboot", "重启"),
            Op::Verify => self.batch_label("Verify", "验证"),
        }
    }

    pub(super) fn step_label(&self, step: &BatchStep) -> String {
        step.operation()
            .map(|kind| self.operation_name(kind))
            .unwrap_or(step.command())
            .to_owned()
    }

    pub(super) fn maintenance_presets(
        &self,
    ) -> [(&'static str, &'static str, &'static [Op]); templates::BUILTIN_COUNT] {
        [
            (
                "batch.template.check",
                self.batch_label("Add preview steps", "添加预览步骤"),
                &[Op::Inspect, Op::Preview],
            ),
            (
                "batch.template.update",
                self.batch_label("System update", "系统更新"),
                &[Op::Inspect, Op::Upgrade, Op::Verify],
            ),
            (
                "batch.template.reboot",
                self.batch_label("Reboot & verify", "重启并验证"),
                &[Op::Reboot],
            ),
        ]
    }

    pub(super) fn maintenance_controls(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let mut group = div().flex().flex_col().gap(metrics.space(spacing::TIGHT));
        let operations = (0..self.batch.steps().len())
            .filter_map(|i| self.batch.operation(i))
            .collect::<Vec<_>>();
        let count = self.batch.targets().len();
        let enabled = count > 0 && !self.batch.is_watching();
        let open = self.batch.templates_open || !operations.is_empty();
        let toggle = if open {
            self.batch_label("Hide templates", "收起模板")
        } else {
            self.batch_label("Linux templates", "Linux 模板")
        };
        group = group.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .ml(-components::button_inset(
                    components::ButtonSize::Compact,
                    metrics,
                ))
                .child(
                    components::compact_button_with_state(
                        self.batch_label("Check updates", "检查更新"),
                        Variant::Ghost,
                        if enabled {
                            ControlState::Resting
                        } else {
                            ControlState::Disabled
                        },
                        metrics,
                    )
                    .id("batch.check")
                    .debug_selector(|| "batch.check".into())
                    .when(enabled, |b| {
                        b.on_click(cx.listener(|this, _, _, cx| this.check_batch_updates(cx)))
                    }),
                )
                .child(
                    components::compact_button(
                        self.batch_label("Templates", "任务模板"),
                        Variant::Ghost,
                        metrics,
                    )
                    .id("batch.templates")
                    .debug_selector(|| "batch.templates".into())
                    .tooltip(components::tooltip(self.batch_label(
                        "Use or manage task templates · F4",
                        "使用或管理任务模板 · F4",
                    )))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.browse_batch_templates(window, cx)),
                    ),
                )
                .when(operations.is_empty(), |row| {
                    row.child(
                        components::compact_button(toggle, Variant::Ghost, metrics)
                            .id("batch.templates.toggle")
                            .debug_selector(|| "batch.templates.toggle".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.batch.templates_open = !this.batch.templates_open;
                                cx.notify();
                            })),
                    )
                }),
        );
        if !open {
            return group;
        }
        {
            let active = if operations.contains(&Op::Upgrade) {
                "batch.template.update"
            } else if operations.contains(&Op::Preview) {
                "batch.template.check"
            } else if operations.len() == 1 && operations[0].reboots() {
                "batch.template.reboot"
            } else {
                ""
            };
            let mut choices = components::segmented_lines(metrics);
            for (id, label, steps) in self.maintenance_presets() {
                choices = choices.child(
                    components::segment(label, active == id, metrics)
                        .id(id)
                        .debug_selector(move || id.to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if active != id {
                                this.batch.add_maintenance(steps, cx);
                            }
                            cx.notify();
                        })),
                );
            }
            group = group.child(choices);
            if operations.is_empty() {
                return group;
            }
        }
        let mut reboots = operations.iter().copied().filter(|op| op.reboots());
        let reboot = reboots.next();
        let multiple = reboots.next().is_some();
        if operations.contains(&Op::Upgrade) || multiple {
            let mut choices = components::segmented(metrics);
            for (id, label, kind) in [
                (
                    "batch.reboot.none",
                    self.batch_label("Skip", "不重启"),
                    None,
                ),
                (
                    "batch.reboot.auto",
                    self.batch_label("If needed · APT", "按需 · APT"),
                    Some(Op::RebootIfNeeded),
                ),
                (
                    "batch.reboot.always",
                    self.batch_label("Always", "始终重启"),
                    Some(Op::Reboot),
                ),
            ] {
                choices = choices.child(
                    components::segment(label, !multiple && kind == reboot, metrics)
                        .id(id)
                        .debug_selector(move || id.to_owned())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if multiple || kind != reboot {
                                this.batch.set_reboot(kind, cx);
                                cx.notify();
                            }
                        })),
                );
            }
            group = group.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::SNUG))
                    .child(components::section_label(
                        self.batch_label("Reboot", "重启策略"),
                        metrics,
                    ))
                    .child(choices),
            );
        }
        let hint = match reboot {
            _ if multiple => self.batch_label(
                "Multiple reboot steps. A policy replaces them all at the first reboot position. Skip removes them all.",
                "有多个重启步骤。选择策略会将它们合并到首次重启的位置。选择「不重启」会全部移除。",
            ),
            Some(Op::RebootIfNeeded) => self.batch_label(
                "APT only. Check /run/reboot-required and verify the new boot ID within 10 min.",
                "仅适用 APT。检查 /run/reboot-required，重启后 10 分钟内验证新启动标识。",
            ),
            Some(_) => self.batch_label(
                "Requires systemd. Verify SSH and a new boot ID within 10 min.",
                "需要 systemd，服务将中断。重启后 10 分钟内重新登录并核对启动标识。",
            ),
            None if operations.contains(&Op::Upgrade) => self.batch_label(
                "APT or DNF · root or passwordless sudo. No reboot requested.",
                "APT 或 DNF · 需要 root 或免密 sudo。不会主动重启。",
            ),
            _ => self.batch_label(
                "APT uses the local index. DNF checks available updates. No packages installed.",
                "APT 使用本地索引，DNF 查询可用更新。检查步骤不会安装软件包。",
            ),
        };
        group.child(components::form_hint(hint, metrics))
    }

    pub(super) fn operation_row(&self, index: usize, op: Op, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HALF))
            .debug_selector(move || format!("batch.operation.{index}"))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(format!("{:02}", index + 1)),
            )
            .child(crate::app::icons::icon(
                match op {
                    Op::Inspect | Op::Preview => Icon::Search,
                    Op::Upgrade => Icon::Download,
                    Op::Verify => Icon::Check,
                    _ => Icon::Refresh,
                },
                metrics.small_icon_size(),
                theme::swatch(palette::ACCENT),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(self.operation_name(op)),
            )
            .child(
                components::icon_only_button(Icon::Trash, metrics)
                    .id(SharedString::from(format!(
                        "batch.operation.remove.{index}"
                    )))
                    .debug_selector(move || format!("batch.operation.remove.{index}"))
                    .tooltip(components::tooltip(copy::ux().batch_step_remove))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.batch.remove_operation(index, cx);
                        cx.notify();
                    })),
            )
    }

    pub(super) fn review_maintenance(&self, task: &BatchTask, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let close = self.batch_page_close("batch.review.close", cx, Self::leave_batch_review);
        let header = components::page_header(
            self.batch_label("Review maintenance", "核对维护任务"),
            None,
            Some(close.into_any_element()),
            metrics,
        )
        .px(self.page_margin());
        // A resumed reboot only reads the boot ID. Do not ask for another
        // reboot when every selected host has already reached that checkpoint.
        let first = task
            .targets()
            .iter()
            .map(|host| host.starts_at() as usize)
            .min()
            .unwrap_or(0);
        let pending = |index: usize| {
            task.targets().iter().any(|host| {
                let start = host.starts_at() as usize;
                index > start || (index == start && host.resume_boot().is_none())
            })
        };
        let reboots = task
            .steps()
            .iter()
            .enumerate()
            .any(|(index, step)| pending(index) && step.operation().is_some_and(Op::reboots));
        let resuming = task
            .targets()
            .iter()
            .any(|host| host.resume_boot().is_some());
        let policy = match task.on_failure() {
            FailurePolicy::StopAfterFailure => copy::ux().batch_failure_stop,
            FailurePolicy::SkipHost => copy::ux().batch_failure_skip,
        };
        let concurrent = format!(
            "{} {}",
            self.batch_label("Concurrent", "并发"),
            task.concurrency()
        );
        let mut body = self
            .batch_body()
            .debug_selector(|| "batch.review".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.emphasis_size())
                            .font_weight(metrics.title_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(copy::fill_count(
                                self.batch_label("{count} hosts", "{count} 台主机"),
                                task.targets().len(),
                            )),
                    )
                    .child(if task.concurrency() > 1 {
                        components::status_words(concurrent, Tone::Warning, metrics)
                    } else {
                        components::form_hint(concurrent, metrics)
                    })
                    .child(components::form_hint(policy, metrics)),
            );
        let queued = self.batch.ui.queue_after.is_some() && self.batch.is_previewing();
        if queued {
            body = body.child(
                components::form_hint(
                    self.batch_label(
                        "Once queued, this task runs automatically after earlier tasks finish.",
                        "加入队列后，本任务将在前序任务结束时自动执行。",
                    ),
                    metrics,
                )
                .debug_selector(|| "batch.review.queue".into()),
            );
        }
        let mut warnings = Vec::new();
        if task.steps()[first..]
            .iter()
            .any(|s| s.operation() == Some(Op::Upgrade))
        {
            let warning=self.batch_label(
                "Package updates may restart services. Check backups and maintenance windows. Requires root or passwordless sudo.",
                "软件包升级可能重启服务。请确认备份和维护窗口，登录用户需要 root 或免密 sudo 权限。",
            );
            warnings.push(warning);
        }
        if reboots || resuming {
            let warning = if reboots {
                self.batch_label(
                    "Hosts may reboot. Verify changed keys independently. Pending reboot checks never repeat a recorded request.",
                    "主机可能重启。指纹变化后请通过独立渠道核对。重试只验证已发出的重启请求。",
                )
            } else {
                self.batch_label(
                    "Verify the previous reboot and continue the remaining steps. No new reboot will be requested.",
                    "重新登录并核对上次重启结果，再继续剩余步骤。不会再次请求重启。",
                )
            };
            warnings.push(warning);
        }
        if !warnings.is_empty() {
            body = body.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "batch.review.warnings".into())
                    .children(
                        warnings
                            .into_iter()
                            .map(|warning| div().whitespace_normal().child(warning)),
                    ),
            );
        }
        let wide = self.batch_has_columns();
        let mut targets = div()
            .id("batch.review.targets")
            .debug_selector(|| "batch.review.targets".into())
            .track_scroll(&self.batch.ui.review_targets)
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.roomy(0.0, spacing::TIGHT))
            .max_h(metrics.scale(if wide {
                HOSTS_BESIDE_MAX_HEIGHT
            } else {
                HOSTS_MAX_HEIGHT
            }))
            .overflow_y_scroll();
        for target in task.targets() {
            let resume = if target.resume_boot().is_some() {
                self.batch_label(" · Verify previous reboot", " · 先验证上次重启")
            } else {
                ""
            };
            targets = targets.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_baseline()
                    .min_w_0()
                    .gap_x(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .child(target.label().to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(metrics.caption_size())
                            .font_family(crate::app::terminal::monospace_family())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(target.destination()),
                    )
                    .child(components::form_hint(
                        format!(
                            "{} {}{resume}",
                            self.batch_label("From step", "起始步骤"),
                            target.starts_at() + 1
                        ),
                        metrics,
                    )),
            );
        }
        let expanded = self.batch.show_builtin_commands;
        let targets =
            components::soft_surface(metrics)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .min_h(metrics.compact_control_height())
                        .child(components::section_label(
                            self.batch_label("Destinations", "目标主机"),
                            metrics,
                        )),
                )
                .child(div().relative().flex_none().child(targets).child(
                    crate::app::scrollbar::bar(
                        "batch.review.targets.scroll",
                        self.batch.ui.review_targets.clone(),
                    ),
                ));
        let mut order = components::soft_surface(metrics).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .mr(-components::button_inset(
                    components::ButtonSize::Compact,
                    metrics,
                ))
                .gap(metrics.space(spacing::SNUG))
                .child(components::section_label(
                    self.batch_label("Execution order", "执行顺序"),
                    metrics,
                ))
                .child(
                    components::compact_button(
                        if expanded {
                            self.batch_label("Hide built-in commands", "收起内置命令")
                        } else {
                            self.batch_label("Show built-in commands", "查看内置命令")
                        },
                        Variant::Ghost,
                        metrics,
                    )
                    .id("batch.review.commands")
                    .debug_selector(|| "batch.review.commands".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.batch.show_builtin_commands = !this.batch.show_builtin_commands;
                        cx.notify();
                    })),
                ),
        );

        for (i, step) in task.steps().iter().enumerate().skip(first) {
            if !pending(i) {
                order = order.child(div().text_size(metrics.label_size()).child(format!(
                    "{:02}   {}",
                    i + 1,
                    self.batch_label(
                        "Reconnect and verify the previous reboot",
                        "重新登录并验证上次重启"
                    )
                )));
                continue;
            }
            let label = step
                .operation()
                .map(|op| self.operation_name(op))
                .unwrap_or(self.batch_label("Custom command", "自定义命令"));
            let mut command = step.command().to_owned();
            if step.operation() == Some(Op::Upgrade)
                && let Some(check) = task.steps()[i + 1..]
                    .iter()
                    .filter_map(BatchStep::operation)
                    .find_map(Op::reboot_check)
            {
                command = format!("{check}\n{command}");
            }
            order = order.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("{:02}   {label}", i + 1)),
                    )
                    .when(expanded || step.operation().is_none(), |item| {
                        item.child(
                            div()
                                .p(metrics.space(spacing::TIGHT))
                                .rounded(px(radius::SMALL))
                                .bg(theme::swatch(palette::SURFACE_SUNKEN))
                                .whitespace_normal()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .child(command),
                        )
                    }),
            );
        }
        let body = body.child(
            div()
                .flex()
                .gap(metrics.space(spacing::SNUG))
                .map(|columns| {
                    if wide {
                        columns
                            .items_start()
                            .child(targets.flex_1())
                            .child(order.flex_1())
                    } else {
                        columns.flex_col().child(targets).child(order)
                    }
                }),
        );
        let footer = components::modal_footer(metrics)
            .child(
                self.editor_button(
                    components::compact_button(
                        if self.batch.view().is_active_run() {
                            self.batch_label("Back to results", "返回结果")
                        } else {
                            self.batch_label("Back to editor", "返回编辑")
                        },
                        Variant::Ghost,
                        metrics,
                    )
                    .id("batch.review.back")
                    .debug_selector(|| "batch.review.back".to_owned()),
                    EditorAction::Back,
                    cx,
                ),
            )
            .child(
                self.editor_button(
                    components::compact_button(
                        if queued {
                            self.batch_queue_label(reboots)
                        } else if reboots {
                            self.batch_label("Run with reboot", "确认执行并允许重启")
                        } else {
                            self.batch_label("Run task", "确认执行")
                        },
                        Variant::Primary,
                        metrics,
                    )
                    .id("batch.review.start")
                    .debug_selector(|| "batch.review.start".to_owned()),
                    EditorAction::Start,
                    cx,
                ),
            );
        self.batch_workspace_card(
            "batch.dialog",
            None,
            ModalContent {
                header,
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            self.batch.ui.review_scroll.clone(),
        )
    }
}

impl ShelluneView {
    pub(super) fn changed_key_review(
        &self,
        request: TrustRequest,
        label: &str,
        previous: &str,
        algorithm: &str,
        fingerprint: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let fingerprint_box = |title: &'static str, value: &str| {
            let mut lines = div()
                .flex()
                .flex_none()
                .flex_col()
                .child(components::section_label(title, metrics));
            for bytes in value.as_bytes().chunks(52) {
                lines = lines.child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_family(crate::app::terminal::monospace_family())
                        .child(String::from_utf8_lossy(bytes).into_owned()),
                );
            }
            lines
        };
        let copy_key = fingerprint.to_owned();
        // As wide as the box, so the height of the box counts the lines the answers wrap to.
        let actions = div()
            .flex()
            .flex_wrap()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "batch.key.actions".into())
            .child(
                components::compact_button(
                    self.batch_label("Copy new key", "复制新指纹"),
                    Variant::Ghost,
                    metrics,
                )
                .id(request.button_id("batch.key.copy"))
                .debug_selector(|| "batch.key.copy".into())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_key.clone()))
                })),
            )
            .child(
                components::compact_button(
                    self.batch_label("Reject", "拒绝登录"),
                    Variant::Soft,
                    metrics,
                )
                .id(request.button_id("batch.key.reject"))
                .debug_selector(|| "batch.key.reject".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_batch_trust(request, TrustAction::Decline, cx)
                })),
            )
            .child(
                components::compact_button(
                    self.batch_label("Verified · sign in", "已核对，继续登录"),
                    Variant::Soft,
                    metrics,
                )
                .id(request.button_id("batch.key.accept"))
                .debug_selector(|| "batch.key.accept".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_batch_trust(request, TrustAction::VerifyChange, cx);
                })),
            );
        let warning=self.batch_label(
            "Check the new key through another trusted channel. This approval applies only to this run. Saved trust is unchanged.",
            "请通过控制台或管理员独立核对新指纹。仅本次任务使用，不修改已保存的信任记录。",
        );
        components::banner(Tone::Danger, metrics)
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "batch.run.key.changed".to_owned())
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.batch_label("SSH host key changed", "SSH 主机指纹已变化")),
            )
            .child(format!("{label} · {algorithm}"))
            .child(components::form_hint(warning, metrics))
            .child(fingerprint_box(
                self.batch_label("Previously trusted", "原指纹"),
                previous,
            ))
            .child(fingerprint_box(
                self.batch_label("Presented now", "新指纹"),
                fingerprint,
            ))
            .child(actions)
    }
}
