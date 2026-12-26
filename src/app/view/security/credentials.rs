//! The password form shares keyboard order, generator and validation for new
//! and existing logins. Editing never prefills the existing secret.
use super::*;

const LENGTH_FIELD_WIDTH: f32 = 78.0;

pub(crate) struct Form {
    pub(super) existing: Option<(CredentialId, VaultRecordVersion)>,
    pub(super) name: Entity<TextField>,
    pub(super) user: Entity<TextField>,
    pub(super) secret: Entity<TextField>,
    pub(super) length: Entity<TextField>,
    classes: [bool; 3],
    pub(super) refusal: Option<String>,
}

impl Form {
    pub(super) fn snapshot(&self, app: &App) -> DialogSnapshot {
        let name = self.name.read(app).text().trim().to_owned();
        let user = self.user.read(app).text().trim().to_owned();
        let password = SecretString::new(self.secret.read(app).text());
        match &self.existing {
            Some((credential, version)) => DialogSnapshot::EditCredential {
                credential: *credential,
                version: version.clone(),
                name,
                user,
                password,
            },
            None => DialogSnapshot::NewCredential {
                name,
                user,
                password,
            },
        }
    }
}

impl ShelluneView {
    pub(super) fn start_password_form(&mut self, id: Option<CredentialId>, cx: &mut Context<Self>) {
        let strings = self.security_strings();
        let (existing, initial_name, initial_user) = match id {
            Some(id) => {
                let Some(meta) = self
                    .security
                    .content
                    .as_ref()
                    .and_then(|content| content.credential(id))
                    .map(|record| record.meta())
                    .filter(|meta| meta.is_live())
                else {
                    return;
                };
                (
                    Some((id, meta.version().clone())),
                    meta.name(),
                    meta.user().unwrap_or_default(),
                )
            }
            None => (None, "", ""),
        };
        let name = self.security_dialog_text_field("", initial_name, false, true, cx);
        let user = self.security_dialog_text_field("", initial_user, false, true, cx);
        let secret = self.security_secret_field(cx);
        secret.update(cx, |field, cx| {
            field.set_placeholder(
                if existing.is_some() {
                    strings.password_keep
                } else {
                    strings.password_enter
                },
                cx,
            );
        });
        let length = self.security_dialog_text_field(
            "",
            &PASSWORD_LENGTH_DEFAULT.to_string(),
            false,
            false,
            cx,
        );
        let owner = cx.entity().downgrade();
        let field_id = length.entity_id();
        length.update(cx, |field, _| {
            field.on_submit(move |_, window, app| {
                let owner = owner.clone();
                window.defer(app, move |_, app| {
                    let _ = owner.update(app, |view, cx| {
                        if matches!(&view.security.dialog, Some(SecurityDialog::Credential(form)) if form.length.entity_id() == field_id) {
                            view.security_generate_password(cx);
                        }
                    });
                });
                false
            });
        });
        TextField::wire_tab_ring(
            &[name.clone(), user.clone(), secret.clone(), length.clone()],
            cx,
        );
        self.field_focus_pending = Some(name.read(cx).focus_handle().clone());
        self.security.dialog = Some(SecurityDialog::Credential(Form {
            existing,
            name,
            user,
            secret,
            length,
            classes: [true; 3],
            refusal: None,
        }));
    }

    fn security_toggle_charset(&mut self, index: usize, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::Credential(form) = dialog
                    && (!form.classes[index] || form.classes.iter().filter(|&&on| on).count() > 1)
                {
                    form.classes[index] = !form.classes[index];
                }
            },
            cx,
        );
    }

    fn security_generate_password(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() {
            return;
        }
        let strings = self.security_strings();
        let Some(SecurityDialog::Credential(form)) = self.security.dialog.as_mut() else {
            return;
        };
        let Some(length) = form
            .length
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|value| (PASSWORD_LENGTH_MIN..=PASSWORD_LENGTH_MAX).contains(value))
        else {
            form.refusal = Some(copy::fill(
                strings.password_length_error,
                &[
                    ("min", &PASSWORD_LENGTH_MIN.to_string()),
                    ("max", &PASSWORD_LENGTH_MAX.to_string()),
                ],
            ));
            self.field_focus_pending = Some(form.length.read(cx).focus_handle().clone());
            form.length.update(cx, |field, cx| {
                field.set_invalid(true, cx);
                field.select_all(cx);
            });
            cx.notify();
            return;
        };
        let [letters, digits, symbols] = form.classes;
        let value = generate_password(length, letters, digits, symbols);
        form.refusal = None;
        form.secret
            .update(cx, |field, cx| field.set_text(value, cx));
        cx.notify();
    }

    pub(super) fn password_form_body(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let editing = form.existing.is_some();
        let selector = if editing {
            "security.dialog.edit-credential"
        } else {
            "security.dialog.new-credential"
        };
        let gap = metrics.space(spacing::SNUG);
        let pair = div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(gap)
            .child(
                self.security_dialog_field(
                    "security.dialog.name",
                    strings.credential_name,
                    Some(&form.name),
                )
                .flex_1(),
            )
            .child(
                self.security_dialog_field(
                    "security.dialog.user",
                    strings.credential_user,
                    Some(&form.user),
                )
                .flex_1(),
            );
        let mut body = self
            .security_dialog_body(selector, cx)
            .child(pair)
            .child(self.security_dialog_field(
                "security.dialog.secret",
                if editing {
                    strings.edit_credential_password
                } else {
                    strings.credential_password
                },
                Some(&form.secret),
            ))
            .children(self.security_strength_meter(Some(&form.secret), cx));
        if let Some((id, _)) = &form.existing {
            let count = self.referencing_records(None, Some(*id)).len();
            if count > 0 {
                body = body.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .whitespace_normal()
                        .debug_selector(|| "security.dialog.shared".to_owned())
                        .child(copy::fill(
                            strings.password_shared,
                            &[("count", &count.to_string())],
                        )),
                );
            }
        }
        let mut choices = div()
            .flex()
            .flex_wrap()
            .gap(metrics.space(spacing::BASE))
            .min_w_0()
            .debug_selector(|| "security.dialog.charsets".to_owned());
        let last = form.classes.iter().filter(|&&on| on).count() == 1;
        for (index, label) in [
            strings.charset_letters,
            strings.charset_digits,
            strings.charset_symbols,
        ]
        .into_iter()
        .enumerate()
        {
            let checked = form.classes[index];
            choices = choices.child(
                security_check(
                    format!("security.dialog.charset.{index}"),
                    label,
                    checked,
                    metrics,
                    cx,
                    move |this, cx| this.security_toggle_charset(index, cx),
                )
                .when(last && checked, |el| {
                    el.opacity(0.65)
                        .cursor_default()
                        .tooltip(components::tooltip(strings.password_one_class))
                }),
            );
        }
        let controls = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(gap)
            .child(components::form_label(
                format!(
                    "{}  ({}–{})",
                    strings.password_length, PASSWORD_LENGTH_MIN, PASSWORD_LENGTH_MAX
                ),
                metrics,
            ))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(metrics.scale(LENGTH_FIELD_WIDTH))
                    .debug_selector(|| "security.dialog.length".to_owned())
                    .child(form.length.clone()),
            )
            .child(div().flex_1().min_w_0())
            .child(
                components::icon_label_button(
                    Icon::Refresh,
                    strings.generate_password,
                    Variant::Secondary,
                    metrics,
                )
                .id("security.dialog.generate.password")
                .debug_selector(|| "security.dialog.generate.password".to_owned())
                .on_click(cx.listener(|view, _, _, cx| view.security_generate_password(cx))),
            );
        body.child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(gap)
                .w_full()
                .min_w_0()
                .mt(metrics.space(spacing::HALF))
                .pt(metrics.space(spacing::BASE))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER_SUBTLE))
                .child(
                    div()
                        .text_size(metrics.label_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(strings.password_generator),
                )
                .child(choices)
                .child(controls),
        )
        .children(
            form.refusal
                .clone()
                .map(|reason| security_refusal_banner(reason, metrics)),
        )
    }
}
