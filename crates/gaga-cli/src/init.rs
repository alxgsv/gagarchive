use super::{Aws, emit, safe_text};
use gaga_app::s3::{S3Uri, SetupAction, SetupPlan};
use gaga_app::{CancellationToken, Error, ErrorKind, Result};
use serde_json::json;
use std::io::{self, BufRead, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

#[derive(clap::Args)]
pub(super) struct Init {
    /// Same-account bucket or prefix, e.g. s3://my-backups/archives/.
    destination: String,
    /// Plan a new bucket. Type its name to confirm creation.
    #[arg(long)]
    create_bucket: bool,
    /// Show the plan without prompting or making changes.
    #[arg(long)]
    dry_run: bool,
}

impl Init {
    pub(super) fn run(
        self,
        aws: &Aws,
        json: bool,
        out: &mut impl Write,
        token: &CancellationToken,
    ) -> Result<()> {
        let prefix: S3Uri = self.destination.parse()?;
        prefix.validate_setup_prefix()?;
        let action = if self.create_bucket {
            SetupAction::CreateBucket
        } else {
            SetupAction::UseExisting
        };
        let client = aws.client()?;
        let plan = client.inspect_setup(&prefix, token)?.plan(action)?;
        show_plan(&plan, json, out)?;
        if self.dry_run || plan.action() == SetupAction::UseExisting {
            return Ok(());
        }

        out.flush()
            .map_err(|_| Error::new(ErrorKind::Unavailable, "flush setup plan"))?;
        let bucket = prefix.bucket();
        confirm(bucket, token)?;
        plan.apply(token)?;
        emit(
            out,
            json,
            json!({"event":"bucket_created","bucket":bucket}),
            format_args!(
                "Created {bucket}. Check the destination with your daily identity before uploading."
            ),
        )
    }
}

fn show_plan(plan: &SetupPlan<'_>, json: bool, out: &mut impl Write) -> Result<()> {
    let target = plan.location();
    let archive = target.archive_class.as_str();
    let index = target.index_class.as_str();
    let bucket = target.prefix.bucket();
    let prefix = target.prefix.key();
    let (changes, description): (&[&str], _) = match plan.action() {
        SetupAction::UseExisting => (&[], "Existing bucket. No changes."),
        SetupAction::CreateBucket => (
            &["create_bucket"],
            "Create a general purpose bucket with private S3 defaults.",
        ),
    };
    emit(
        out,
        json,
        json!({
            "event":"setup_plan",
            "account":target.identity.account, "arn":target.identity.arn,
            "region":target.region, "bucket":bucket, "prefix":prefix,
            "bucket_exists":target.bucket_exists, "changes":changes,
            "archive_class":archive, "index_class":index,
            "required_permissions":plan.required_permissions(),
        }),
        format_args!(
            "Account {} ({})\nDestination {} in {}\nDefault classes  .gga {archive}, .ggi {index}\n{description}\nSetup requires {}.\nCheck privacy, lifecycle rules and upload access separately.",
            target.identity.account,
            safe_text(&target.identity.arn),
            safe_text(&format!("s3://{bucket}/{prefix}")),
            safe_text(&target.region),
            plan.required_permissions().join(", ")
        ),
    )
}

fn confirm(bucket: &str, token: &CancellationToken) -> Result<()> {
    token.check()?;
    eprintln!("Type {bucket} to create this bucket, or press Enter to cancel.");
    // Ctrl+C sets the process cancellation token. Keep checking it while
    // the terminal is waiting for a line, and bound input from a pipe.
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut line = String::new();
        // One byte beyond the longest name plus CRLF detects truncation.
        let result = io::stdin().lock().take(66).read_line(&mut line);
        let _ = send.send(result.map(|_| line));
    });
    loop {
        token.check()?;
        match receive.recv_timeout(Duration::from_millis(100)) {
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Ok(Ok(line))
                if line
                    .strip_suffix("\r\n")
                    .or_else(|| line.strip_suffix('\n'))
                    .unwrap_or(&line)
                    == bucket =>
            {
                return Ok(());
            }
            _ => {
                return Err(Error::new(
                    ErrorKind::Cancelled,
                    "bucket creation not confirmed",
                ));
            }
        }
    }
}
