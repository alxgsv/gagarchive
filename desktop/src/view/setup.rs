use super::*;
use crate::setup::{Review, Wizard};
use gaga_app::s3::SetupAction;

impl Desktop {
    fn setup_fields(&self, action: SetupAction, cx: &Context<Self>) -> Div {
        let existing = action == SetupAction::UseExisting;
        let mode = |id, label, action| {
            segment(
                id,
                label,
                existing == (action == SetupAction::UseExisting),
                cx,
            )
            .flex_1()
            .on_click(cx.listener(move |this, _, w, cx| this.setup_form(action, w, cx)))
        };
        v_flex()
            .gap(px(12.))
            .child(caption("Use an AWS profile already configured on this computer, or leave the fields blank for the AWS defaults. Credentials stay with the AWS provider.", cx))
            .child(segmented(
                [
                    mode("setup-existing", "Existing bucket", SetupAction::UseExisting),
                    mode("setup-new", "New bucket", SetupAction::CreateBucket),
                ],
                cx,
            ))
            .child(
                field("s3-uri", "Bucket or folder", "Bucket or folder", &self.s3_uri, false)
                    .child(caption("Use s3://my-bucket or s3://my-bucket/archives/ in your AWS account.", cx).px(px(2.))),
            )
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_start()
                    .child(field("s3-profile", "AWS profile", "AWS profile", &self.s3_profile, false).flex_1())
                    .child(field("s3-region", "AWS region", "AWS region", &self.s3_region, false).flex_1()),
            )
            .child(caption(if existing {
                "Checks the caller identity, bucket region and permission to list the prefix. Makes no changes to AWS."
            } else {
                "Review the account, region and required permissions before creating anything. In us-east-1, create the bucket manually and check it here."
            }, cx).px(px(2.)))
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
        let summary = rows(
            [
                property("Destination", review.address.uri.clone(), cx),
                property(
                    "AWS profile",
                    review
                        .address
                        .profile
                        .clone()
                        .unwrap_or_else(|| "Environment defaults".into()),
                    cx,
                ),
                property("Region", target.region.clone(), cx),
                property("Account", target.identity.account.clone(), cx),
                property("Caller ARN", target.identity.arn.clone(), cx),
                property("Setup access", review.permissions.join(", "), cx),
                property(
                    "Upload defaults",
                    format!(
                        ".gga {} · .ggi {}",
                        target.archive_class.as_str(),
                        target.index_class.as_str()
                    ),
                    cx,
                ),
            ],
            cx,
        );
        v_flex()
            .gap(px(12.))
            .child(div().line_height(px(18.)).child(text))
            .child(summary)
            .child(
                caption("Setup does not verify upload or restore access, bucket privacy or lifecycle rules.", cx)
                    .px(px(2.)),
            )
            .when(creating, |body| {
                body.child(
                    field(
                        "setup-confirm",
                        "Confirm bucket name",
                        "Confirm bucket name",
                        &self.setup_confirmation,
                        false,
                    )
                    .child(
                        caption(format!("Type {} to enable creation.", target.prefix.bucket()), cx)
                            .px(px(2.)),
                    ),
                )
            })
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
        let done = matches!(step, Wizard::Review(review) if review.pending.is_none());
        let mut dialog = Dialog::new("setup-panel", title, 500., height)
            .error(error.map(str::to_owned))
            .footer(
                button("setup-back", "Back")
                    .on_click(cx.listener(|this, _, w, cx| this.back_from_setup(w, cx))),
            )
            .footer(div().flex_1())
            .footer(
                button("setup-close", if done { "Done" } else { "Cancel" })
                    .on_click(cx.listener(|this, _, w, cx| this.close_s3_panel(w, cx))),
            );
        if matches!(step, Wizard::Form(_)) {
            dialog = dialog.header(self.saved_button(cx));
        }
        dialog = match step {
            Wizard::Form(action) => dialog.footer(
                button(
                    "setup-check",
                    if *action == SetupAction::CreateBucket {
                        "Review Plan"
                    } else {
                        "Check Access"
                    },
                )
                .primary()
                .on_click(cx.listener(|this, _, w, cx| this.inspect_setup(w, cx))),
            ),
            Wizard::Review(review) if review.pending.is_some() => {
                let input = self.setup_confirmation.read(cx);
                dialog.footer(
                    button("setup-create", "Create Bucket")
                        .primary()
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
                dialog
                    .footer(button("setup-save", "Save Location…").on_click(cx.listener(
                        move |this, _, w, cx| this.location_dialog(Some(address.clone()), w, cx),
                    )))
                    .footer(
                        button("setup-browse", "Browse")
                            .primary()
                            .on_click(cx.listener(|this, _, w, cx| this.browse_setup(w, cx))),
                    )
            }
        };
        dialog.body(body, cx)
    }
}
