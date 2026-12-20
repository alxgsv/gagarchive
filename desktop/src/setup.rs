//! The form is editable only before inspection. Creation consumes the plan
//! displayed to the user, including the original client and caller identity.
use super::{Busy, Desktop, errors, locations::Address, make_s3_client};
use gaga_app::{
    CancellationToken, ErrorKind,
    s3::{AwsError, SetupAction, SetupLocation, SetupPlan},
};
use gpui_kit::*;

pub(super) enum Wizard {
    Form(SetupAction),
    Review(Box<Review>),
}

pub(super) struct Review {
    pub address: Address,
    pub location: SetupLocation,
    pub permissions: &'static [&'static str],
    pub pending: Option<SetupPlan<'static>>,
}

impl Review {
    fn new(mut address: Address, plan: SetupPlan<'_>) -> Self {
        let location = plan.location().clone();
        // Save the resolved region even when the SDK supplied it.
        address.region = Some(location.region.clone());
        Self {
            address,
            location,
            permissions: plan.required_permissions(),
            pending: (plan.action() == SetupAction::CreateBucket).then(|| plan.into_owned()),
        }
    }
}

fn failure(error: gaga_app::Error, applying: bool) -> String {
    if error.kind() == ErrorKind::Cancelled {
        return "AWS setup cancelled.".into();
    }
    if AwsError::from_error(&error) == Some(AwsError::AccessDenied) {
        return if applying {
            "AWS denied access. Check the bucket and the permissions to list and create it."
        } else {
            "AWS denied access. Check the account, bucket owner and permission to list the bucket."
        }
        .into();
    }
    match error.kind() {
        ErrorKind::AlreadyExists => {
            "This bucket name is in use. Check the existing bucket or choose another name.".into()
        }
        ErrorKind::SourceChanged => {
            "The AWS identity or bucket changed. Check the destination again.".into()
        }
        ErrorKind::NotFound => {
            "Bucket not found. Check the name or choose New bucket to review creation.".into()
        }
        ErrorKind::Unsupported if error.operation().starts_with("create the bucket manually") =>
            "Create the bucket manually in us-east-1, then check it as an existing bucket.".into(),
        ErrorKind::Unsupported if error.operation() == "choose an unreserved general purpose bucket name" =>
            "This bucket name is reserved. Avoid names starting with xn--, sthree- or amzn-s3-demo- and names ending in -an.".into(),
        _ => {
            let detail = if error.operation().starts_with("cannot verify the bucket region") {
                "The bucket region could not be verified. Check your AWS region.".to_owned()
            } else {
                errors::explain(error)
            };
            if applying {
                format!("Could not confirm bucket creation. Check the existing bucket before trying again. {detail}")
            } else {
                detail
            }
        }
    }
}

impl Desktop {
    pub(super) fn open_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_locked() {
            self.open_s3_panel(window, cx);
        }
        if self.busy.is_some() {
            return;
        }
        let Some(panel) = &mut self.s3_open else {
            return;
        };
        if panel.restore_index || panel.folder.is_some() {
            return;
        }
        if !self.s3_version.read(cx).value().trim().is_empty() {
            panel.error = Some("Clear the object version before setting up a bucket.".into());
            cx.notify();
            return;
        }
        self.setup_form(SetupAction::UseExisting, window, cx);
    }

    pub(super) fn setup_form(
        &mut self,
        action: SetupAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(panel) = &mut self.s3_open else {
            return;
        };
        panel.setup = Some(Wizard::Form(action));
        panel.error = None;
        self.setup_confirmation
            .update(cx, |field, cx| field.set_value("", window, cx));
        self.s3_uri.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    pub(super) fn back_from_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.s3_open else {
            return;
        };
        if let Some(Wizard::Review(review)) = &panel.setup {
            let action = if review.pending.is_some() {
                SetupAction::CreateBucket
            } else {
                SetupAction::UseExisting
            };
            self.setup_form(action, window, cx);
        } else {
            panel.setup = None;
            panel.error = None;
            self.s3_uri.update(cx, |field, cx| field.focus(window, cx));
            cx.notify();
        }
    }

    fn setup_task(
        &mut self,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> CancellationToken {
        let token = CancellationToken::default();
        self.busy = Some(Busy::Running {
            label,
            token: token.clone(),
            progress: Default::default(),
            show_bytes: false,
            job_id: None,
            pause_requested: false,
        });
        self.focus.focus(window, cx);
        cx.notify();
        token
    }

    pub(super) fn inspect_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(Wizard::Form(action)) = self.s3_open.as_ref().and_then(|p| p.setup.as_ref())
        else {
            return;
        };
        let action = *action;
        let address = match Address::parse_setup(
            &self.s3_uri.read(cx).value(),
            &self.s3_profile.read(cx).value(),
            &self.s3_region.read(cx).value(),
        ) {
            Ok(address) => address,
            Err(error) => {
                if let Some(panel) = &mut self.s3_open {
                    panel.error = Some(error);
                }
                cx.notify();
                return;
            }
        };
        let factory = self.s3_factory();
        let token = self.setup_task("Checking AWS account and bucket…", window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let check = token.clone();
            let result = cx
                .background_spawn(async move {
                    check.check()?;
                    let location = address.location();
                    let client = make_s3_client(&factory, location.aws)?;
                    let plan = client.inspect_setup(&location.uri, &check)?.plan(action)?;
                    Ok::<_, gaga_app::Error>(Review::new(address, plan))
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                let Some(panel) = &mut this.s3_open else {
                    return;
                };
                match token.check().and(result) {
                    Ok(review) => {
                        panel.error = None;
                        panel.setup = Some(Wizard::Review(Box::new(review)));
                        this.setup_confirmation.update(cx, |field, cx| {
                            field.set_value("", window, cx);
                            if action == SetupAction::CreateBucket {
                                field.focus(window, cx);
                            }
                        });
                    }
                    Err(error) => {
                        panel.error = Some(failure(error, false));
                        this.s3_uri.update(cx, |field, cx| field.focus(window, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn create_bucket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(panel) = &mut self.s3_open else {
            return;
        };
        let Some(Wizard::Review(review)) = &mut panel.setup else {
            return;
        };
        let field = self.setup_confirmation.read(cx);
        if field.is_composing() || field.value().as_ref() != review.location.prefix.bucket() {
            return;
        }
        // A failed or ambiguous write must go through a fresh inspection.
        let Some(plan) = review.pending.take() else {
            return;
        };
        let token = self.setup_task("Creating S3 bucket…", window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = cx.background_spawn(async move { plan.apply(&token) }).await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(()) => {
                        this.focus.focus(window, cx);
                    }
                    Err(error) => {
                        this.setup_form(SetupAction::UseExisting, window, cx);
                        if let Some(panel) = &mut this.s3_open {
                            panel.error = Some(failure(error, true));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn browse_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.s3_open else {
            return;
        };
        let Some(Wizard::Review(review)) = &panel.setup else {
            return;
        };
        if review.pending.is_some() {
            return;
        }
        let address = review.address.clone();
        panel.setup = None;
        self.set_address(&address, window, cx);
        self.list_folder(address, Vec::new(), window, cx);
    }
}
