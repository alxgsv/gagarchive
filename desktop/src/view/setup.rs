use super::*;
use crate::setup::{Review, Wizard};
use gaga_app::s3::SetupAction;
use gpui_kit::component::input::InputState;

fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn field(id: &'static str, name: &'static str, input: &Entity<InputState>) -> Div {
    v_flex()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .child(name),
        )
        .child(Input::new(input).id(id).aria_label(name).small().h(px(28.)))
}

fn detail(label: &'static str, value: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .items_start()
        .child(hint(label, cx).w(px(108.)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .child(value.into()),
        )
}

impl Desktop {
    fn setup_fields(&self, action: SetupAction, cx: &Context<Self>) -> Div {
        let existing = action == SetupAction::UseExisting;
        v_flex().gap_3()
            .child(hint("Use an AWS profile already configured on this computer, or leave the fields blank for the AWS defaults. Credentials stay with the AWS provider.", cx))
            .child(h_flex().gap_2()
                .child(Button::new("setup-existing").small().secondary()
                    .label("Existing bucket").selected(existing)
                    .on_click(cx.listener(|this, _, w, cx| this.setup_form(SetupAction::UseExisting, w, cx))))
                .child(Button::new("setup-new").small().secondary()
                    .label("New bucket").selected(!existing)
                    .on_click(cx.listener(|this, _, w, cx| this.setup_form(SetupAction::CreateBucket, w, cx)))))
            .child(field("s3-uri", "Bucket or folder", &self.s3_uri)
                .child(hint("Use s3://my-bucket or s3://my-bucket/archives/ in your AWS account.", cx)))
            .child(h_flex().gap_3()
                .child(field("s3-profile", "AWS profile", &self.s3_profile).flex_1())
                .child(field("s3-region", "AWS region", &self.s3_region).flex_1()))
            .child(hint(if existing {
                "Checks the caller identity, bucket region and permission to list the prefix. Makes no changes to AWS."
            } else {
                "Review the account, region and required permissions before creating anything. In us-east-1, create the bucket manually and check it here."
            }, cx))
    }

    fn setup_summary(&self, review: &Review, cx: &Context<Self>) -> Div {
        let target = &review.location;
        let creating = review.pending.is_some();
        let text = if creating {
            "Create one general purpose bucket with private S3 defaults. No changes to AWS profiles or policies."
        } else if target.bucket_exists {
            "The bucket is accessible. The account, region and prefix listing were checked. No changes were made."
        } else {
            "Bucket created. Check access with your daily AWS profile before uploading."
        };
        let summary = v_flex()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .child(detail("Destination", review.address.uri.clone(), cx))
            .child(detail(
                "AWS profile",
                review
                    .address
                    .profile
                    .clone()
                    .unwrap_or_else(|| "Environment defaults".into()),
                cx,
            ))
            .child(detail("Region", target.region.clone(), cx))
            .child(detail("Account", target.identity.account.clone(), cx))
            .child(detail("Caller ARN", target.identity.arn.clone(), cx))
            .child(detail("Setup access", review.permissions.join(", "), cx))
            .child(detail(
                "Upload defaults",
                format!(
                    ".gga {} · .ggi {}",
                    target.archive_class.as_str(),
                    target.index_class.as_str()
                ),
                cx,
            ));
        v_flex().gap_3()
            .child(div().text_size(px(13.)).child(text))
            .child(summary)
            .child(hint("Setup does not verify upload or restore access, bucket privacy or lifecycle rules.", cx))
            .when(creating, |body| body
                .child(field("setup-confirm", "Confirm bucket name", &self.setup_confirmation)
                    .child(hint(format!("Type {} to enable creation.", target.prefix.bucket()), cx))))
    }

    pub(super) fn setup_panel(
        &self,
        step: &Wizard,
        error: Option<&str>,
        height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let title = match step {
            Wizard::Form(_) => "Set Up AWS",
            Wizard::Review(review) if review.pending.is_some() => "Review Bucket Creation",
            Wizard::Review(review) if review.location.bucket_exists => "Bucket Checked",
            Wizard::Review(_) => "Bucket Created",
        };
        let body = match step {
            Wizard::Form(action) => self.setup_fields(*action, cx),
            Wizard::Review(review) => self.setup_summary(review, cx),
        };
        let buttons = h_flex()
            .gap_2()
            .flex_shrink_0()
            .child(
                Button::new("setup-back")
                    .small()
                    .label("Back")
                    .on_click(cx.listener(|this, _, w, cx| this.back_from_setup(w, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("setup-close")
                    .small()
                    .label(
                        if matches!(step, Wizard::Review(r) if r.pending.is_none()) {
                            "Done"
                        } else {
                            "Cancel"
                        },
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.close_s3_panel(w, cx))),
            );
        let buttons = match step {
            Wizard::Form(action) => buttons.child(
                Button::new("setup-check")
                    .small()
                    .primary()
                    .label(if *action == SetupAction::CreateBucket {
                        "Review Plan"
                    } else {
                        "Check Access"
                    })
                    .on_click(cx.listener(|this, _, w, cx| this.inspect_setup(w, cx))),
            ),
            Wizard::Review(review) if review.pending.is_some() => {
                let input = self.setup_confirmation.read(cx);
                buttons.child(
                    Button::new("setup-create")
                        .small()
                        .primary()
                        .label("Create Bucket")
                        .disabled(
                            input.is_composing()
                                || input.value().as_ref() != review.location.prefix.bucket(),
                        )
                        .on_click(cx.listener(|this, event: &ClickEvent, w, cx| {
                            // Enter may activate other buttons, but must never create a bucket.
                            if !matches!(event, ClickEvent::Keyboard(key) if key.button == KeyboardButton::Enter) {
                                this.create_bucket(w, cx);
                            }
                        })),
                )
            }
            Wizard::Review(review) => {
                let address = review.address.clone();
                buttons
                    .child(
                        Button::new("setup-save")
                            .small()
                            .label("Save Location…")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.location_dialog(Some(address.clone()), w, cx)
                            })),
                    )
                    .child(
                        Button::new("setup-browse")
                            .small()
                            .primary()
                            .label("Browse")
                            .on_click(cx.listener(|this, _, w, cx| this.browse_setup(w, cx))),
                    )
            }
        };
        v_flex()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.15))
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("setup-panel")
                    .w(px(514.))
                    .max_h(height)
                    .p_4()
                    .gap_3()
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().sidebar)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .when(matches!(step, Wizard::Form(_)), |row| {
                                row.child(self.saved_button(cx))
                            }),
                    )
                    .child(
                        v_flex()
                            .id("setup-body")
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .pr_1()
                            .child(body.flex_shrink_0()),
                    )
                    .when_some(error, |card, message| {
                        card.child(
                            div()
                                .text_size(px(12.))
                                .text_color(cx.theme().danger)
                                .child(message.to_owned()),
                        )
                    })
                    .child(buttons),
            )
            .into_any_element()
    }
}
