//! S3 owns the temporary copy. Local bookmarks only identify what to check on relaunch.
use super::{Browser, Desktop, S3ClientFactory, S3Location, browser, errors, make_s3_client};
use gaga_app::{
    ArchiveOptions, CancellationToken, OperationContext, Pairing,
    s3::{
        AwsOptions, ObjectMetadata, RestoreAction, RestoreOptions, RestoreState, RestoreStatus,
        RestoreTier, S3Uri,
    },
};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Serialize, Deserialize)]
struct Selection {
    archive_id: [u8; 16],
    digest: [u8; 32],
    size: u64,
    ids: Vec<usize>,
    bytes: u64,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Pin {
    #[serde(default)]
    version_id: Option<String>,
    size: u64,
    etag: Option<String>,
}

impl From<&ObjectMetadata> for Pin {
    fn from(object: &ObjectMetadata) -> Self {
        Self {
            version_id: object.version_id.clone(),
            size: object.size,
            etag: object.etag.clone(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Target {
    pub uri: String,
    // Only the ID entered in the form. The observed version belongs to the pin.
    pub version: Option<String>,
    pub profile: Option<String>,
    pub region: Option<String>,
    pin: Option<Pin>,
    selection: Option<Selection>,
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

impl Target {
    fn aws(&self) -> AwsOptions {
        AwsOptions {
            profile: self.profile.clone(),
            region: self.region.clone(),
        }
    }

    pub fn selected(&self) -> Option<(usize, u64)> {
        self.selection
            .as_ref()
            .filter(|s| !s.ids.is_empty())
            .map(|s| (s.ids.len(), s.bytes))
    }

    pub fn observed_version(&self) -> Option<&str> {
        self.pin
            .as_ref()
            .and_then(|pin| pin.version_id.as_deref())
            .or(self.version.as_deref())
    }

    fn request_version(&self) -> Option<&str> {
        self.version
            .as_deref()
            .or_else(|| self.observed_version().filter(|id| *id != "null"))
    }

    fn status(&self, factory: &Option<S3ClientFactory>) -> Result<RestoreStatus, String> {
        let uri = S3Uri::parse_object(&self.uri).map_err(errors::explain)?;
        let client = make_s3_client(factory, self.aws()).map_err(errors::explain)?;
        let status = client
            .restore_status(&uri, self.request_version())
            .map_err(errors::explain)?;
        let object = &status.object;
        if self
            .pin
            .as_ref()
            .is_some_and(|pin| pin != &Pin::from(object))
        {
            return Err("The S3 object changed. Review the current archive separately.".into());
        }
        if let Some(selection) = &self.selection {
            let wrong_id = object.archive_id.as_ref().is_some_and(|id| {
                let expected: String = selection
                    .archive_id
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                !id.replace('-', "").eq_ignore_ascii_case(&expected)
            });
            if wrong_id || object.size != selection.size {
                return Err(
                    "This archive does not match the open index. Check the archive version.".into(),
                );
            }
        }
        Ok(status)
    }

    fn open(
        &self,
        factory: &Option<S3ClientFactory>,
        status: &RestoreStatus,
    ) -> Result<Arc<Browser>, String> {
        let uri = S3Uri::parse_object(&self.uri).map_err(errors::explain)?;
        let client = make_s3_client(factory, self.aws()).map_err(errors::explain)?;
        let source = client
            .open_checked(&uri, self.version.as_deref(), &status.object)
            .map_err(errors::explain)?;
        let mut ignore = |_| {};
        let browser = Browser::from_options(
            ArchiveOptions::s3(source, None),
            self.uri.clone(),
            &mut OperationContext::new(&mut ignore),
        )
        .map_err(errors::explain)?;
        // Row IDs are meaningful only in the exact index used to make the selection.
        if browser.report.pairing == Pairing::Unchecked
            || self.selection.as_ref().is_some_and(|s| {
                browser.report.root_digest != s.digest
                    || browser.report.info.archive_id != s.archive_id
                    || browser.report.info.archive_size != s.size
                    || s.ids
                        .iter()
                        .any(|&id| id as u64 >= browser.report.info.entry_count)
            })
        {
            return Err(
                "The restored archive does not match the selected index. Nothing was extracted."
                    .into(),
            );
        }
        Ok(Arc::new(browser))
    }

    fn same_object(&self, other: &Self) -> bool {
        self.uri == other.uri && self.pin.is_some() && self.pin == other.pin
    }

    fn bookmark(&mut self, dir: Option<&Path>, object: &ObjectMetadata) -> bool {
        if self.file.is_some() {
            return true;
        }
        // Keep the submitted identity in memory even if local storage fails.
        // The POST may have succeeded despite a lost response.
        self.pin = Some(Pin::from(object));
        dir.is_some_and(|dir| self.save(dir).is_ok())
    }

    /// S3 keeps one temporary copy per object, so the latest request replaces
    /// earlier bookmarks for it.
    fn save(&mut self, dir: &Path) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut temp, self)?;
        temp.as_file().sync_all()?;
        let path = temp.path().with_extension("json");
        let earlier = saved(dir);
        temp.persist_noclobber(&path)?;
        self.file = Some(path);
        // Only now is it safe to drop the old record of this restore.
        for old in earlier.iter().filter(|old| old.same_object(self)) {
            if let Some(file) = &old.file {
                let _ = fs::remove_file(file);
            }
        }
        Ok(())
    }
}

fn saved(dir: &Path) -> Vec<Target> {
    let mut targets = Vec::new();
    if let Ok(files) = fs::read_dir(dir) {
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && file.file_type().is_ok_and(|kind| kind.is_file())
                && file.metadata().is_ok_and(|meta| meta.len() <= 64 * 1024)
                && let Ok(data) = fs::read(&path)
                && let Ok(mut target) = serde_json::from_slice::<Target>(&data)
                && let Some(pin) = &mut target.pin
                && target.uri.ends_with(".gga")
            {
                // Earlier bookmarks stored the observed version in the form field.
                if pin.version_id.is_none() {
                    pin.version_id = target.version.take();
                }
                target.file = Some(path);
                targets.push(target);
            }
        }
    }
    targets
}

pub(super) struct Bookmark {
    pub target: Target,
    pub state: Option<RestoreState>,
    pub checking: bool,
}

pub(super) struct Restores {
    pub dir: Option<PathBuf>,
    pub bookmarks: Vec<Bookmark>,
    pub panel: Option<Panel>,
}

impl Restores {
    pub fn new() -> Self {
        Self {
            dir: std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state/gaga/restores")),
            bookmarks: Vec::new(),
            panel: None,
        }
    }

    fn update(&mut self, target: &Target, state: Option<RestoreState>) {
        let Some(path) = &target.file else { return };
        if let Some(entry) = self
            .bookmarks
            .iter_mut()
            .find(|entry| entry.target.file.as_ref() == Some(path))
        {
            entry.state = state;
            entry.checking = false;
        } else {
            // `Target::save` replaced the files of these entries.
            self.bookmarks
                .retain(|entry| !entry.target.same_object(target));
            self.bookmarks.push(Bookmark {
                target: target.clone(),
                state,
                checking: false,
            });
        }
    }

    fn start_checks(&mut self, targets: &[Target]) {
        for target in targets {
            if !self
                .bookmarks
                .iter()
                .any(|entry| entry.target.file == target.file)
            {
                self.bookmarks.push(Bookmark {
                    target: target.clone(),
                    state: None,
                    checking: true,
                });
            }
        }
        self.bookmarks.sort_by(|a, b| {
            a.target
                .uri
                .cmp(&b.target.uri)
                .then_with(|| a.target.file.cmp(&b.target.file))
        });
    }

    fn finish_check(&mut self, target: &Target, state: Option<RestoreState>) {
        // Forget or a newer manual check takes precedence over startup work.
        if let Some(entry) = self
            .bookmarks
            .iter_mut()
            .find(|entry| entry.checking && entry.target.file == target.file)
        {
            entry.state = state;
            entry.checking = false;
        }
    }
}

pub(super) struct Panel {
    pub target: Target,
    pub status: Option<RestoreStatus>,
    pub options: RestoreOptions,
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    pub warning: Option<String>,
}

impl Panel {
    pub fn can_submit(&self) -> bool {
        self.busy.is_none()
            && self
                .status
                .as_ref()
                .is_some_and(|s| matches!(s.state, RestoreState::Cold | RestoreState::Expired))
    }
}

impl Desktop {
    pub(super) fn load_restores(&self, cx: &mut Context<Self>) {
        let Some(dir) = self.restores.dir.clone() else {
            return;
        };
        let factory = self.s3_factory();
        cx.spawn(async move |view, cx| {
            let targets = cx.background_spawn(async move { saved(&dir) }).await;
            if view
                .update(cx, |this, cx| {
                    this.restores.start_checks(&targets);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            for target in targets {
                // The previous HEAD may have taken long enough for the user
                // to forget this bookmark or check it manually.
                match view.update(cx, |this, _| {
                    this.restores
                        .bookmarks
                        .iter()
                        .any(|entry| entry.checking && entry.target.file == target.file)
                }) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => break,
                }
                let factory = factory.clone();
                let (target, state) = cx
                    .background_spawn(async move {
                        let state = target.status(&factory).ok().map(|s| s.state);
                        (target, state)
                    })
                    .await;
                if view
                    .update(cx, |this, cx| {
                        this.restores.finish_check(&target, state);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn forget_restore(&mut self, target: &Target, cx: &mut Context<Self>) {
        let Some(path) = &target.file else { return };
        if let Err(e) = fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            if let Some(panel) = &mut self.s3_open {
                panel.error = Some("Could not remove the local restore bookmark.".into());
            }
        } else {
            self.restores
                .bookmarks
                .retain(|b| b.target.file.as_ref() != Some(path));
        }
        cx.notify();
    }

    pub(super) fn has_detached_index(&self) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|browser| browser.report.pairing == Pairing::Unchecked)
    }

    fn index_archive(&self) -> Option<String> {
        self.index_aws.as_ref()?;
        let name = &self.browser.as_ref()?.name;
        Some(format!("{}.gga", name.strip_suffix(".ggi")?))
    }

    pub(super) fn review_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.restores.panel.is_some() {
            return;
        }
        let (uri, aws, version, link_index) = if let Some(panel) = &mut self.s3_open {
            let location = S3Location::parse(
                &self.s3_uri.read(cx).value(),
                &self.s3_profile.read(cx).value(),
                &self.s3_region.read(cx).value(),
            );
            let Ok(location) = location else {
                panel.error = Some("Enter an S3 archive location ending in .gga.".into());
                cx.notify();
                return;
            };
            if !location.uri.key().ends_with(".gga") {
                panel.error = Some(
                    "Open the .ggi index to select files, or enter its .gga archive here.".into(),
                );
                cx.notify();
                return;
            }
            let version = self.s3_version.read(cx).value().trim().to_owned();
            (
                browser::s3_name(&location.uri),
                location.aws,
                (!version.is_empty()).then_some(version),
                panel.restore_index,
            )
        } else if let (Some(uri), Some(aws)) = (self.index_archive(), self.index_aws.clone()) {
            (uri, aws, None, true)
        } else {
            // A local index carries no bucket, key or profile.
            if self.has_detached_index() {
                self.open_s3_panel(window, cx);
                if let Some(panel) = &mut self.s3_open {
                    panel.restore_index = true;
                }
            }
            return;
        };
        let selection = self.browser.as_ref().filter(|_| link_index).map(|browser| {
            let ids = self.selected_ids();
            Selection {
                archive_id: browser.report.info.archive_id,
                digest: browser.report.root_digest,
                size: browser.report.info.archive_size,
                bytes: browser.selected_bytes(&ids),
                ids,
            }
        });
        let target = Target {
            uri,
            version,
            profile: aws.profile,
            region: aws.region,
            selection,
            pin: None,
            file: None,
        };
        self.review_target(target, window, cx);
    }

    pub(super) fn review_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.s3_open = None;
        self.restores.panel = Some(Panel {
            target,
            status: None,
            options: RestoreOptions::default(),
            busy: None,
            error: None,
            warning: None,
        });
        self.focus.focus(window, cx);
        self.refresh_restore(cx);
    }

    pub(super) fn close_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .restores
            .panel
            .as_ref()
            .is_some_and(|p| p.busy.is_some())
        {
            return;
        }
        self.restores.panel = None;
        self.close_s3_panel(window, cx);
    }

    pub(super) fn edit_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self
            .restores
            .panel
            .take_if(|p| p.busy.is_none() && p.target.file.is_none())
        else {
            return;
        };
        let target = panel.target;
        self.open_s3_panel(window, cx);
        if let Some(open) = &mut self.s3_open {
            open.restore_index = target.selection.is_some();
        }
        for (input, value) in [
            (&self.s3_uri, Some(target.uri)),
            (&self.s3_profile, target.profile),
            (&self.s3_region, target.region),
            (&self.s3_version, target.version),
        ] {
            input.update(cx, |input, cx| {
                input.set_value(value.unwrap_or_default(), window, cx)
            });
        }
    }

    pub(super) fn refresh_restore(&mut self, cx: &mut Context<Self>) {
        let factory = self.s3_factory();
        let Some(panel) = &mut self.restores.panel else {
            return;
        };
        if panel.busy.is_some() {
            return;
        }
        panel.busy = Some("Checking S3…");
        panel.error = None;
        panel.status = None;
        let target = panel.target.clone();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move { target.status(&factory) })
                .await;
            let _ = view.update(cx, |this, cx| {
                let Some(panel) = &mut this.restores.panel else {
                    return;
                };
                panel.busy = None;
                match result {
                    Ok(status) => panel.status = Some(status),
                    Err(message) => panel.error = Some(message),
                }
                let target = panel.target.clone();
                let state = panel.status.as_ref().map(|s| s.state);
                this.restores.update(&target, state);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_restore_tier(&mut self, tier: RestoreTier, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.restores.panel
            && panel.can_submit()
        {
            panel.options.tier = tier;
            cx.notify();
        }
    }

    pub(super) fn adjust_restore_days(&mut self, delta: i32, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.restores.panel
            && panel.can_submit()
        {
            panel.options.days = panel.options.days.saturating_add(delta).max(1);
            cx.notify();
        }
    }

    /// This is the only desktop path allowed to issue a RestoreObject request.
    pub(super) fn request_restore(&mut self, cx: &mut Context<Self>) {
        let factory = self.s3_factory();
        let Some(panel) = &mut self.restores.panel else {
            return;
        };
        if !panel.can_submit() {
            return;
        }
        let Some(status) = panel.status.take() else {
            return;
        };
        panel.busy = Some("Requesting restore…");
        panel.error = None;
        panel.warning = None;
        let mut target = panel.target.clone();
        let options = panel.options;
        let dir = self.restores.dir.clone();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let (target, save_failed, result) = cx
                .background_spawn(async move {
                    let mut save_failed = false;
                    let result = (|| {
                        let uri = S3Uri::parse_object(&target.uri)?;
                        let client = make_s3_client(&factory, target.aws())?;
                        let version = target.version.clone();
                        client.restore_checked(
                            &uri,
                            version.as_deref(),
                            &status.object,
                            options,
                            &CancellationToken::default(),
                            || {
                                save_failed = !target.bookmark(dir.as_deref(), &status.object);
                            },
                        )
                    })();
                    // A concurrent request may already be running at the final HEAD.
                    // Preserve this selection even when no further POST was needed.
                    if let Ok(plan) = &result
                        && plan.action == RestoreAction::AlreadyInProgress
                        && plan.before.state == RestoreState::Restoring
                    {
                        save_failed = !target.bookmark(dir.as_deref(), &plan.before.object);
                    }
                    (target, save_failed, result)
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                let Some(panel) = &mut this.restores.panel else {
                    return;
                };
                panel.busy = None;
                if save_failed {
                    panel.warning = Some(
                        "Could not save locally. Keep the URI and version to check S3 later."
                            .into(),
                    );
                }
                panel.target = target.clone();
                match result {
                    Ok(plan) => {
                        let mut status = plan.before;
                        if matches!(
                            plan.action,
                            RestoreAction::Accepted | RestoreAction::AlreadyInProgress
                        ) {
                            status.state = RestoreState::Restoring;
                            status.expires_at = None;
                        }
                        panel.status = Some(status);
                    }
                    Err(e) => {
                        panel.error = Some(format!(
                            "{} Refresh status before retrying.",
                            errors::explain(e)
                        ))
                    }
                }
                let state = panel.status.as_ref().map(|s| s.state);
                this.restores.update(&target, state);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_restored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let factory = self.s3_factory();
        let Some(panel) = &mut self.restores.panel else {
            return;
        };
        if panel.busy.is_some() || !panel.status.as_ref().is_some_and(|s| s.state.available()) {
            return;
        }
        let Some(status) = panel.status.take() else {
            return;
        };
        panel.busy = Some("Verifying archive…");
        let target = panel.target.clone();
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let ids = target
                .selection
                .as_ref()
                .map(|s| s.ids.clone())
                .unwrap_or_default();
            let result = cx
                .background_spawn(async move { target.open(&factory, &status) })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                match result {
                    Ok(browser) => {
                        this.restores.panel = None;
                        this.notice = None;
                        this.show_browser(browser, None, ids, window, cx);
                    }
                    Err(error) => {
                        if let Some(panel) = &mut this.restores.panel {
                            panel.busy = None;
                            panel.error = Some(error);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{PathBuf, Pin, RestoreState, Restores, Selection, Target, saved};

    fn target(name: &str) -> Target {
        Target {
            uri: format!("s3://photos/{name}.gga"),
            version: None,
            profile: None,
            region: None,
            pin: None,
            selection: None,
            file: Some(PathBuf::from(format!("{name}.json"))),
        }
    }

    #[test]
    #[cfg(unix)]
    fn new_bookmark_directory_and_file_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state/restores");
        let mut bookmark = target("album");
        bookmark.save(&dir).unwrap();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(bookmark.file.as_deref().unwrap()), 0o600);
    }

    #[test]
    fn saving_replaces_only_bookmarks_for_the_same_object() {
        let dir = tempfile::tempdir().unwrap();
        let save = |name: &str, etag: &str, ids: &[usize]| {
            let mut target = target(name);
            target.file = None;
            target.pin = Some(Pin {
                version_id: None,
                size: 301,
                etag: Some(etag.into()),
            });
            target.selection = Some(Selection {
                archive_id: [0; 16],
                digest: [0; 32],
                size: 301,
                ids: ids.to_vec(),
                bytes: 1,
            });
            target.save(dir.path()).unwrap();
            target
        };
        let first = save("album", "v1", &[0]);
        let changed = save("album", "v2", &[0]);
        let other = save("trip", "v1", &[0]);
        let latest = save("album", "v1", &[1, 2]);
        assert!(!first.file.unwrap().exists());
        let files = saved(dir.path());
        assert_eq!(files.len(), 3);
        for kept in [&changed, &other, &latest] {
            let file = files.iter().find(|t| t.file == kept.file).unwrap();
            assert_eq!(file.selected(), kept.selected());
        }
    }

    #[test]
    fn startup_lists_all_bookmarks_before_head_and_ignores_stale_results() {
        let mut restores = Restores::new();
        let a = target("a");
        let b = target("b");
        restores.start_checks(&[b.clone(), a.clone()]);
        assert_eq!(restores.bookmarks.len(), 2);
        assert_eq!(restores.bookmarks[0].target.uri, a.uri);
        assert!(restores.bookmarks.iter().all(|entry| entry.checking));
        restores.bookmarks.remove(0);
        restores.update(&b, Some(RestoreState::Restored));
        restores.finish_check(&a, Some(RestoreState::Online));
        restores.finish_check(&b, Some(RestoreState::Restoring));
        assert_eq!(restores.bookmarks.len(), 1);
        assert_eq!(restores.bookmarks[0].state, Some(RestoreState::Restored));
        assert!(!restores.bookmarks[0].checking);
    }

    #[test]
    fn bookmark_keeps_null_response_separate_from_explicit_query() {
        for requested in [None, Some("null")] {
            let mut target = target("null-version");
            target.version = requested.map(String::from);
            target.pin = Some(Pin {
                size: 301,
                etag: None,
                version_id: Some("null".into()),
            });
            let saved = serde_json::to_vec(&target).unwrap();
            let loaded: Target = serde_json::from_slice(&saved).unwrap();
            assert_eq!(loaded.request_version(), requested);
            assert_eq!(loaded.observed_version(), Some("null"));
        }
    }
}
