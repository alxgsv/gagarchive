mod assets;
mod browser;
mod errors;
mod locations;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod restore;
mod s3_browser;
mod setup;
#[cfg(test)]
mod test_support;
mod view;

use browser::{Browser, Page, Row};
use gaga_app::{
    CancellationToken, Compression, OperationContext, PackJobStatus, PackJobs, PackOptions,
    PackReport, Pairing, Progress as OperationProgress,
    s3::{
        ArchiveClass, AwsOptions, JobStatus as UploadJobStatus, ResumeReport, S3Client, S3Uri,
        TransferOptions, UploadJobOptions, UploadJobs, UploadSource,
    },
};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone)]
struct S3Location {
    uri: S3Uri,
    aws: AwsOptions,
}

impl S3Location {
    fn parse(uri: &str, profile: &str, region: &str) -> Result<Self, String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("Enter an S3 location like s3://bucket/archive.gga.".into());
        }
        let parsed = S3Uri::parse_object(uri)
            .map_err(|_| "Enter an S3 location like s3://bucket/archive.gga.".to_owned())?;
        let key = parsed.key().to_ascii_lowercase();
        if !(key.ends_with(".gga") || key.ends_with(".ggi")) {
            return Err("S3 location must end in .gga or .ggi.".into());
        }
        let optional = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        Ok(Self {
            uri: parsed,
            aws: AwsOptions {
                profile: optional(profile),
                region: optional(region),
            },
        })
    }

    fn parse_archive_destination(
        uri: &str,
        profile: &str,
        region: &str,
        upload: bool,
    ) -> Result<Self, String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("Enter an S3 archive destination like s3://bucket/archive.gga.".into());
        }
        let parsed = uri.parse::<S3Uri>().map_err(|_| {
            "Enter an S3 archive destination like s3://bucket/archive.gga.".to_owned()
        })?;
        let prefix = upload && (parsed.key().is_empty() || parsed.key().ends_with('/'));
        if !prefix && !parsed.key().ends_with(".gga") {
            if upload {
                return Err("Enter a .gga destination, a bucket, or a prefix ending in /.".into());
            }
            return Err("S3 archive destination must end in .gga.".into());
        }
        let optional = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        Ok(Self {
            uri: parsed,
            aws: AwsOptions {
                profile: optional(profile),
                region: optional(region),
            },
        })
    }
}

#[derive(Clone)]
struct S3Estimate {
    target: S3Location,
    index: S3Uri,
    storage_class: ArchiveClass,
    max_archive_bytes: u64,
    max_index_bytes: u64,
    part_bytes: u64,
    scratch_bytes: u64,
    stage_prefix: String,
    upload_source: Option<UploadSource>,
}

impl S3Estimate {
    fn archive(&self) -> String {
        browser::s3_name(&self.target.uri)
    }

    fn index(&self) -> String {
        browser::s3_name(&self.index)
    }
}

struct S3Open {
    setup: Option<setup::Wizard>,
    folder: Option<Arc<s3_browser::Folder>>,
    cursor: Option<usize>,
    scroll: ScrollHandle,
    restore_index: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArchiveMode {
    LocalPack,
    S3Pack,
    Upload,
}

#[derive(Clone)]
struct CreateOptions {
    source: PathBuf,
    compression: Compression,
    external_index: bool,
    resumable: bool,
    mode: ArchiveMode,
    s3_storage_class: ArchiveClass,
    s3_estimate: Option<Box<S3Estimate>>,
    error: Option<String>,
}

impl CreateOptions {
    fn is_s3(&self) -> bool {
        self.mode != ArchiveMode::LocalPack
    }

    fn is_upload(&self) -> bool {
        self.mode == ArchiveMode::Upload
    }

    fn new(source: PathBuf) -> Self {
        Self {
            source,
            compression: Compression::Auto,
            external_index: false,
            resumable: false,
            mode: ArchiveMode::LocalPack,
            s3_storage_class: ArchiveClass::DeepArchive,
            s3_estimate: None,
            error: None,
        }
    }
}

struct JobsView {
    generation: u64,
    refresh_seq: u64,
    jobs: Vec<PackJobStatus>,
    s3_jobs: Vec<UploadJobStatus>,
    loaded: bool,
    load_error: Option<String>,
    action_error: Option<String>,
    pending: Option<String>,
}

#[derive(Clone, Copy)]
enum JobAction {
    Pause,
    Cancel,
}

fn default_jobs_dir() -> Option<PathBuf> {
    std::env::var_os("GAGA_JOBS_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state/gaga/jobs"))
        })
        .filter(|path| !path.as_os_str().is_empty())
}

type S3ClientFactory = Arc<dyn Fn(AwsOptions) -> gaga_app::Result<S3Client> + Send + Sync>;

fn make_s3_client(
    factory: &Option<S3ClientFactory>,
    aws: AwsOptions,
) -> gaga_app::Result<S3Client> {
    match factory {
        Some(factory) => factory(aws),
        None => S3Client::new(aws),
    }
}

fn normalize_path(path: &Path) -> gaga_app::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                gaga_app::Error::new(gaga_app::ErrorKind::Unavailable, "resolve source path")
                    .with_source(error)
            })?
            .join(path)
    };
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                match fs::canonicalize(&candidate) {
                    Ok(canonical) => resolved = canonical,
                    Err(_) => resolved.push(part),
                }
            }
        }
    }
    Ok(resolved)
}

fn check_job_store_outside_source(root: &Path, source: &Path) -> gaga_app::Result<PathBuf> {
    let source = source.canonicalize().map_err(|error| {
        gaga_app::Error::new(gaga_app::ErrorKind::Unavailable, "resolve source path")
            .with_source(error)
    })?;
    let resolved = normalize_path(root)?;
    if resolved.starts_with(&source) {
        return Err(gaga_app::Error::new(
            gaga_app::ErrorKind::Unsupported,
            "choose a job store outside the source tree",
        ));
    }
    Ok(resolved)
}

fn jobs_root(dir: Option<PathBuf>) -> gaga_app::Result<PathBuf> {
    let path = dir.ok_or_else(|| {
        gaga_app::Error::new(
            gaga_app::ErrorKind::Unsupported,
            "set GAGA_JOBS_DIR for persistent jobs",
        )
    })?;
    normalize_path(&path)
}

fn jobs_store(dir: Option<PathBuf>) -> gaga_app::Result<PackJobs> {
    PackJobs::new(jobs_root(dir)?)
}

fn upload_store(dir: Option<PathBuf>) -> gaga_app::Result<UploadJobs> {
    UploadJobs::new(jobs_root(dir)?)
}

fn list_jobs(dir: Option<PathBuf>) -> gaga_app::Result<(Vec<PackJobStatus>, Vec<UploadJobStatus>)> {
    let root = jobs_root(dir)?;
    let packs = PackJobs::new(&root)?.list()?;
    let uploads = UploadJobs::new(&root)?.list()?;
    Ok((packs, uploads))
}

fn same_job(left: &PackJobStatus, right: &PackJobStatus) -> bool {
    left.id == right.id
        && left.phase == right.phase
        && left.running == right.running
        && left.pause_requested == right.pause_requested
        && left.completed_entries == right.completed_entries
        && left.total_entries == right.total_entries
        && left.durable_bytes == right.durable_bytes
        && left.destination == right.destination
}

fn create_job_error_notice(activity: &str, name: &str, job_id: &str, reason: &str) -> String {
    let reason = reason.trim_end_matches('.');
    format!("{activity} for {name} stopped: {reason}. Job {job_id} remains in Jobs.")
}

fn same_jobs(left: &[PackJobStatus], right: &[PackJobStatus]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(left, right)| same_job(left, right))
}

fn same_upload_job(left: &UploadJobStatus, right: &UploadJobStatus) -> bool {
    left.id == right.id
        && left.phase == right.phase
        && left.running == right.running
        && left.pause_requested == right.pause_requested
        && left.confirmed_bytes == right.confirmed_bytes
        && left.archive_bytes == right.archive_bytes
        && left.direct_pack == right.direct_pack
        && left.archive_bytes_estimated == right.archive_bytes_estimated
        && left.aws.profile == right.aws.profile
        && left.aws.region == right.aws.region
}

fn same_upload_jobs(left: &[UploadJobStatus], right: &[UploadJobStatus]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(left, right)| same_upload_job(left, right))
}

enum Resumed {
    Local(PackReport),
    Upload(ResumeReport),
}

enum JobOutcome {
    Completed(u64),
    CompletedUpload { sent_bytes: u64, reused_bytes: u64 },
    Paused,
    UploadPaused,
    Failed(String),
}

impl JobOutcome {
    fn action_error(&self) -> Option<String> {
        match self {
            Self::Failed(error) => Some(error.clone()),
            _ => None,
        }
    }

    fn notice(self, id: &str) -> String {
        match self {
            Self::Completed(entries) => format!("Completed job {id} · {entries} entries."),
            Self::CompletedUpload {
                sent_bytes,
                reused_bytes,
            } => format!(
                "Completed job {id} · {} sent · {} reused.",
                view::bytes(sent_bytes),
                view::bytes(reused_bytes)
            ),
            Self::Paused => "Packing paused.".into(),
            Self::UploadPaused => "Upload paused.".into(),
            Self::Failed(error) => error,
        }
    }
}

enum Request {
    Open,
    Extract {
        browser: Arc<Browser>,
        ids: Vec<usize>,
        folders: usize,
    },
    Create {
        options: CreateOptions,
    },
}

enum Action {
    Open(PathBuf),
    OpenS3(S3Location),
    Extract {
        browser: Arc<Browser>,
        path: PathBuf,
        ids: Vec<usize>,
        folders: usize,
    },
    Create {
        options: CreateOptions,
        destination: PathBuf,
    },
    TransferS3 {
        options: CreateOptions,
        estimate: Box<S3Estimate>,
    },
}

impl Action {
    fn from_local(request: Request, path: PathBuf) -> Self {
        match request {
            Request::Open => Self::Open(path),
            Request::Extract {
                browser,
                ids,
                folders,
            } => Self::Extract {
                browser,
                path,
                ids,
                folders,
            },
            Request::Create { options } => Self::Create {
                options,
                destination: path,
            },
        }
    }
}

enum Outcome {
    Opened(Arc<Browser>),
    Extracted {
        count: usize,
        folders: usize,
    },
    Created {
        destination: PathBuf,
        report: PackReport,
        browser: gaga_app::Result<Arc<Browser>>,
    },
    CreatePaused {
        destination: PathBuf,
        job_id: String,
    },
    CreateStoppedBeforeJob,
    CreateJobError {
        destination: PathBuf,
        job_id: String,
        error: gaga_app::Error,
    },
    CreatedS3 {
        archive: String,
        index: String,
        storage_class: ArchiveClass,
        report: Option<PackReport>,
        browser: gaga_app::Result<Arc<Browser>>,
    },
    CreateS3Paused {
        archive: String,
        job_id: String,
    },
    CreateS3JobError {
        archive: String,
        job_id: String,
        error: gaga_app::Error,
    },
    CreateS3Incomplete {
        archive: String,
        error: gaga_app::Error,
        job_dir: PathBuf,
        stage: String,
    },
}

fn destination_directory(source: &Path) -> PathBuf {
    source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn suggested_archive_name(source: &Path) -> String {
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("archive");
    format!("{name}.gga")
}

fn is_archive_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gga"))
}

fn archive_destination(path: PathBuf) -> PathBuf {
    let mut path: PathBuf = path.components().collect();
    if is_archive_path(&path) {
        path.set_extension("gga");
        return path;
    }
    let suffix = if path.as_os_str().as_encoded_bytes().ends_with(b".") {
        "gga"
    } else {
        ".gga"
    };
    let mut name = path.into_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

enum Busy {
    Choosing,
    Estimating {
        token: CancellationToken,
    },
    Running {
        label: &'static str,
        token: CancellationToken,
        progress: OperationProgress,
        show_bytes: bool,
        job_id: Option<String>,
        pause_requested: bool,
    },
}

struct Desktop {
    browser: Option<Arc<Browser>>,
    filter: Entity<InputState>,
    page: Page,
    selected: usize,
    checked: BTreeSet<usize>,
    anchor: Option<usize>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    busy: Option<Busy>,
    create_options: Option<CreateOptions>,
    create_s3_uri: Entity<InputState>,
    create_s3_profile: Entity<InputState>,
    create_s3_region: Entity<InputState>,
    restores: restore::Restores,
    restored_ids: Vec<usize>,
    index_aws: Option<AwsOptions>,
    setup_confirmation: Entity<InputState>,
    s3_version: Entity<InputState>,
    locations: locations::Locations,
    previous_folder: Option<Arc<s3_browser::Folder>>,
    s3_open: Option<S3Open>,
    s3_uri: Entity<InputState>,
    s3_profile: Entity<InputState>,
    s3_region: Entity<InputState>,
    #[cfg(test)]
    s3_client_factory: Option<S3ClientFactory>,
    jobs: Option<JobsView>,
    jobs_dir: Option<PathBuf>,
    next_jobs_generation: u64,
    resuming_jobs: BTreeMap<String, CancellationToken>,
    notice: Option<String>,
    inspector: bool,
    #[cfg(target_os = "macos")]
    icons: std::cell::RefCell<macos::FileIcons>,
}

impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, window, cx| {
            view::set_appearance(window.appearance(), cx);
            cx.notify();
        })
        .detach();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search paths"));
        cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) && !this.is_locked() {
                this.load_page(0, cx);
            }
        })
        .detach();
        let create_s3_uri =
            cx.new(|cx| InputState::new(window, cx).placeholder("s3://bucket/archive.gga"));
        let create_s3_profile =
            cx.new(|cx| InputState::new(window, cx).placeholder("AWS profile (optional)"));
        let create_s3_region =
            cx.new(|cx| InputState::new(window, cx).placeholder("AWS region (optional)"));
        for input in [
            create_s3_uri.clone(),
            create_s3_profile.clone(),
            create_s3_region.clone(),
        ] {
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(options) = &mut this.create_options
                    && options.is_s3()
                {
                    let had_estimate = options.s3_estimate.take().is_some();
                    let had_error = options.error.take().is_some();
                    if had_estimate || had_error {
                        cx.notify();
                    }
                }
            })
            .detach();
        }
        let setup_confirmation =
            cx.new(|cx| InputState::new(window, cx).placeholder("Exact bucket name"));
        cx.subscribe(&setup_confirmation, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let s3_version =
            cx.new(|cx| InputState::new(window, cx).placeholder("Object version ID (optional)"));
        let s3_uri = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("s3://bucket/folder/ or an archive or index URI")
        });
        cx.subscribe(&s3_uri, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let s3_profile =
            cx.new(|cx| InputState::new(window, cx).placeholder("AWS profile (optional)"));
        let s3_region =
            cx.new(|cx| InputState::new(window, cx).placeholder("AWS region (optional)"));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            browser: None,
            filter,
            page: Page::default(),
            selected: 0,
            checked: BTreeSet::new(),
            anchor: None,
            focus,
            scroll: ScrollHandle::default(),
            busy: None,
            create_options: None,
            create_s3_uri,
            create_s3_profile,
            create_s3_region,
            restores: restore::Restores::new(),
            restored_ids: Vec::new(),
            index_aws: None,
            setup_confirmation,
            s3_version,
            locations: locations::Locations::new(window, cx),
            previous_folder: None,
            s3_open: None,
            s3_uri,
            s3_profile,
            s3_region,
            #[cfg(test)]
            s3_client_factory: None,
            jobs: None,
            jobs_dir: default_jobs_dir(),
            next_jobs_generation: 0,
            resuming_jobs: BTreeMap::new(),
            notice: None,
            inspector: true,
            #[cfg(target_os = "macos")]
            icons: Default::default(),
        }
    }

    fn s3_factory(&self) -> Option<S3ClientFactory> {
        #[cfg(test)]
        {
            self.s3_client_factory.clone()
        }
        #[cfg(not(test))]
        {
            None
        }
    }

    fn is_locked(&self) -> bool {
        self.busy.is_some()
            || self.create_options.is_some()
            || self.restores.panel.is_some()
            || self.s3_open.is_some()
            || self.jobs.is_some()
    }

    fn show_browser(
        &mut self,
        browser: Arc<Browser>,
        aws: Option<AwsOptions>,
        ids: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.set_window_title(&browser.name);
        self.previous_folder = self.s3_open.take().and_then(|panel| panel.folder);
        self.index_aws = aws.filter(|_| browser.report.pairing == Pairing::Unchecked);
        self.browser = Some(browser);
        self.restored_ids = ids;
        #[cfg(target_os = "macos")]
        self.icons.get_mut().clear(cx);
        let restored_selection = !self.restored_ids.is_empty();
        self.filter.update(cx, |filter, cx| {
            filter.set_value("", window, cx);
            if !restored_selection {
                filter.focus(window, cx);
            }
        });
        if restored_selection {
            self.focus.focus(window, cx);
        }
        self.load_page(0, cx);
    }

    fn load_page(&mut self, offset: usize, cx: &mut Context<Self>) {
        if let Some(browser) = &self.browser {
            let filter = self.filter.read(cx).value();
            if !filter.is_empty() {
                self.restored_ids.clear();
            }
            self.page = if self.restored_ids.is_empty() {
                browser.page(&filter, offset)
            } else {
                browser.selection_page(&self.restored_ids)
            };
            self.selected = 0;
            self.checked = self.restored_ids.iter().copied().collect();
            self.anchor = None;
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_locked()
            && let Some(row) = self.page.rows.get(index)
        {
            self.selected = index;
            self.anchor = Some(row.id);
            self.scroll.scroll_to_item(index);
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn select_range(&mut self, anchor: usize, target: usize) {
        let Some(anchor_index) = self.page.rows.iter().position(|row| row.id == anchor) else {
            return;
        };
        let Some(target_index) = self.page.rows.iter().position(|row| row.id == target) else {
            return;
        };
        let (low, high) = if anchor_index <= target_index {
            (anchor_index, target_index)
        } else {
            (target_index, anchor_index)
        };
        for row in &self.page.rows[low..=high] {
            self.checked.insert(row.id);
        }
        self.selected = target_index;
        self.scroll.scroll_to_item(target_index);
    }

    fn click_select(
        &mut self,
        index: usize,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_locked() || modifiers.alt || modifiers.function {
            return;
        }
        let Some(row) = self.page.rows.get(index) else {
            return;
        };
        let id = row.id;
        if modifiers.shift {
            let anchor = self.anchor.unwrap_or_else(|| {
                self.page
                    .rows
                    .get(self.selected)
                    .map_or(id, |current| current.id)
            });
            if !self.checked.contains(&anchor)
                && self.checked.is_empty()
                && let Some(current) = self.page.rows.get(self.selected)
            {
                self.checked.insert(current.id);
            }
            self.anchor = Some(anchor);
            self.select_range(anchor, id);
        } else if modifiers.secondary(cx) {
            if self.checked.is_empty()
                && let Some(current) = self.page.rows.get(self.selected)
                && current.id != id
            {
                self.checked.insert(current.id);
            }
            self.selected = index;
            self.anchor = Some(id);
            if !self.checked.remove(&id) {
                self.checked.insert(id);
            }
        } else {
            self.checked.clear();
            self.selected = index;
            self.anchor = Some(id);
        }
        self.scroll.scroll_to_item(self.selected);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Toggles only this entry, even when a modified row click would also check
    /// the cursor row. Shift extends a range as it does on the row.
    fn click_check(
        &mut self,
        index: usize,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.alt || modifiers.function {
            return;
        }
        if modifiers.shift {
            self.click_select(index, modifiers, window, cx);
        } else {
            self.toggle_entry(index, window, cx);
        }
    }

    fn toggle_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        let Some(row) = self.page.rows.get(index) else {
            return;
        };
        let id = row.id;
        self.selected = index;
        self.anchor = Some(id);
        if !self.checked.remove(&id) {
            self.checked.insert(id);
        }
        self.scroll.scroll_to_item(index);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn extend_selection(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() || index >= self.page.rows.len() {
            return;
        }
        let target = self.page.rows[index].id;
        let anchor = self.anchor.unwrap_or_else(|| {
            self.page
                .rows
                .get(self.selected)
                .map_or(target, |row| row.id)
        });
        self.anchor = Some(anchor);
        self.select_range(anchor, target);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn select_all_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() || self.page.rows.is_empty() {
            return;
        }
        self.checked = self.page.rows.iter().map(|row| row.id).collect();
        self.selected = self.selected.min(self.page.rows.len() - 1);
        self.anchor = self.page.rows.get(self.selected).map(|row| row.id);
        self.scroll.scroll_to_item(self.selected);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn has_selection(&self) -> bool {
        !self.checked.is_empty() || self.page.rows.get(self.selected).is_some()
    }

    fn turn_page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.page.offset + self.page.rows.len();
        let offset = match forward {
            true if next < self.page.total => next,
            false if self.page.offset > 0 => self.page.previous,
            _ => return,
        };
        if !self.is_locked() {
            self.load_page(offset, cx);
            self.focus.focus(window, cx);
        }
    }

    fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        self.filter.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        self.inspector = !self.inspector;
        cx.notify();
    }

    fn can_extract(&self) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|b| b.report.pairing != Pairing::Unchecked)
            && self.has_selection()
    }

    fn selected_ids(&self) -> Vec<usize> {
        if self.checked.is_empty() {
            self.page
                .rows
                .get(self.selected)
                .map(|row| row.id)
                .into_iter()
                .collect()
        } else {
            self.checked.iter().copied().collect()
        }
    }

    fn extract(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return;
        }
        let folders = if self.checked.is_empty() {
            usize::from(
                self.page
                    .rows
                    .get(self.selected)
                    .is_some_and(|row| row.directory),
            )
        } else {
            self.page
                .rows
                .iter()
                .filter(|row| row.directory && self.checked.contains(&row.id))
                .count()
        };
        if let Some(browser) = &self.browser
            && browser.report.pairing != Pairing::Unchecked
        {
            self.choose(
                Request::Extract {
                    browser: browser.clone(),
                    ids,
                    folders,
                },
                window,
                cx,
            );
        }
    }

    fn open_s3_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        self.s3_open = Some(S3Open {
            setup: None,
            folder: None,
            cursor: None,
            scroll: ScrollHandle::default(),
            error: None,
            restore_index: false,
        });
        for input in [
            &self.s3_uri,
            &self.s3_profile,
            &self.s3_region,
            &self.s3_version,
        ] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.s3_uri.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn close_s3_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.s3_open = None;
        if self.browser.is_some() {
            self.filter.update(cx, |filter, cx| {
                filter.focus(window, cx);
            });
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn submit_s3(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.s3_open.is_none() {
            return;
        }
        match self.current_address(cx) {
            Ok(address) if address.folder() => self.list_folder(address, Vec::new(), window, cx),
            Ok(_)
                if self
                    .s3_open
                    .as_ref()
                    .is_some_and(|panel| panel.restore_index) =>
            {
                self.review_restore(window, cx);
            }
            Ok(address) => {
                if let Some(panel) = &mut self.s3_open {
                    panel.error = None;
                }
                self.run_s3(address.location(), window, cx);
            }
            Err(message) => {
                if let Some(panel) = &mut self.s3_open {
                    panel.error = Some(message);
                }
                cx.notify();
            }
        }
    }

    fn reset_creation_s3_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [
            &self.create_s3_uri,
            &self.create_s3_profile,
            &self.create_s3_region,
        ] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn select_creation_destination(
        &mut self,
        s3: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(options) = &mut self.create_options else {
            return;
        };
        if options.is_upload() {
            return;
        }
        if options.is_s3() != s3 {
            options.mode = if s3 {
                ArchiveMode::S3Pack
            } else {
                ArchiveMode::LocalPack
            };
            options.s3_estimate = None;
            options.error = None;
        }
        if s3 {
            self.create_s3_uri
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn estimate_s3_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(options) = self.create_options.clone() else {
            return;
        };
        let upload = options.is_upload();
        let mut target = match S3Location::parse_archive_destination(
            self.create_s3_uri.read(cx).value().as_ref(),
            self.create_s3_profile.read(cx).value().as_ref(),
            self.create_s3_region.read(cx).value().as_ref(),
            upload,
        ) {
            Ok(target) => target,
            Err(message) => {
                if let Some(options) = &mut self.create_options {
                    options.error = Some(message);
                }
                cx.notify();
                return;
            }
        };
        if let Some(options) = &mut self.create_options {
            options.error = None;
            options.s3_estimate = None;
        }
        let token = CancellationToken::default();
        self.busy = Some(Busy::Estimating {
            token: token.clone(),
        });
        self.focus.focus(window, cx);
        let source = options.source;
        let listing = self
            .browser
            .as_ref()
            .filter(|browser| upload && browser.local_archive() == Some(source.as_path()))
            .map(|browser| browser.report.clone());
        let compression = options.compression;
        let resumable = options.resumable;
        let storage_class = options.s3_storage_class;
        let jobs_dir = self.jobs_dir.clone();
        let factory = self.s3_factory();
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    token.check()?;
                    let client = make_s3_client(&factory, target.aws.clone())?;
                    let work_dir = if resumable {
                        token.check()?;
                        let root = jobs_root(jobs_dir)?;
                        if upload {
                            UploadJobs::new(&root)?;
                            Some(root)
                        } else {
                            let root = check_job_store_outside_source(&root, &source)?;
                            UploadJobs::new(&root)?;
                            Some(check_job_store_outside_source(&root, &source)?)
                        }
                    } else {
                        None
                    };
                    token.check()?;
                    let mut ignore = |_| {};
                    let ctx = &mut OperationContext {
                        cancellation: token,
                        on_progress: &mut ignore,
                    };
                    let settings = TransferOptions {
                        storage_class,
                        work_dir,
                        part_bytes: None,
                    };
                    let transfer = if upload {
                        client.upload(
                            &source,
                            target.uri.clone(),
                            settings,
                            Default::default(),
                            ctx,
                        )?
                    } else {
                        let mut pack = PackOptions::s3(source, target.uri.clone());
                        pack.compression = compression;
                        client.pack(&pack, settings, ctx)?
                    };
                    ctx.cancellation.check()?;
                    let upload_source = transfer.upload_source();
                    if let (Some(pin), Some(listing)) = (&upload_source, &listing)
                        && !pin.matches_listing(listing)
                    {
                        return Err(gaga_app::Error::new(
                            gaga_app::ErrorKind::SourceChanged,
                            "local archive changed since opening",
                        ));
                    }
                    let plan = transfer.plan();
                    // Upload resolves bucket and prefix destinations using the source filename.
                    target.uri = plan.archive.clone();
                    let estimate = S3Estimate {
                        upload_source,
                        target,
                        index: plan.index.clone(),
                        storage_class: plan.storage_class,
                        max_archive_bytes: plan.max_archive_bytes,
                        max_index_bytes: plan.max_index_bytes,
                        part_bytes: plan.part_bytes,
                        scratch_bytes: plan.scratch_bytes,
                        stage_prefix: format!("s3://{}/.gaga/jobs/", plan.archive.bucket()),
                    };
                    drop(transfer);
                    Ok::<_, gaga_app::Error>(estimate)
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                if matches!(this.busy, Some(Busy::Estimating { .. })) {
                    this.busy = None;
                }
                if let Some(options) = &mut this.create_options
                    && options.is_s3()
                {
                    match result {
                        Ok(estimate) => {
                            options.s3_estimate = Some(Box::new(estimate));
                            options.error = None;
                        }
                        Err(error) => {
                            options.error = Some(errors::explain(error));
                        }
                    }
                }
                if this
                    .create_options
                    .as_ref()
                    .is_some_and(|options| options.is_s3())
                {
                    this.create_s3_uri
                        .update(cx, |input, cx| input.focus(window, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_source(ArchiveMode::LocalPack, window, cx);
    }

    fn upload_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_source(ArchiveMode::Upload, window, cx);
    }

    fn upload_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_locked()
            && let Some(path) = self
                .browser
                .as_ref()
                .and_then(|browser| browser.local_archive())
        {
            self.show_source(path.to_owned(), ArchiveMode::Upload, window, cx);
        }
    }

    fn show_source(
        &mut self,
        source: PathBuf,
        mode: ArchiveMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode == ArchiveMode::Upload && !is_archive_path(&source) {
            self.notice = Some(
                "Choose a local .gga archive to upload. Its embedded index will be used.".into(),
            );
            cx.notify();
            return;
        }
        self.reset_creation_s3_inputs(window, cx);
        self.create_options = Some(CreateOptions {
            mode,
            ..CreateOptions::new(source)
        });
        if mode == ArchiveMode::Upload {
            self.create_s3_uri
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn choose_source(&mut self, mode: ArchiveMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        self.busy = Some(Busy::Choosing);
        cx.notify();
        let source = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: mode != ArchiveMode::Upload,
            multiple: false,
            prompt: Some(
                if mode == ArchiveMode::Upload {
                    "Choose .gga Archive"
                } else {
                    "Choose"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |view, cx| {
            let answer = source.await;
            let _ = view.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                    let source = paths.pop().expect("one source path");
                    this.busy = None;
                    this.show_source(source, mode, window, cx);
                }
                Ok(Ok(None)) => {
                    this.busy = None;
                    cx.notify();
                }
                _ => {
                    this.busy = None;
                    this.notice = Some("Could not select a local path. Try again.".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn cancel_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.create_options = None;
        if self.browser.is_some() {
            self.filter.update(cx, |filter, cx| {
                filter.focus(window, cx);
            });
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn start_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.jobs_dir.is_none()
            && self
                .create_options
                .as_ref()
                .is_some_and(|options| options.resumable)
        {
            if let Some(options) = &mut self.create_options {
                options.error = Some("Set GAGA_JOBS_DIR to use resumable jobs.".into());
            }
            cx.notify();
            return;
        }
        if let Some(options) = &mut self.create_options {
            options.error = None;
        }
        let Some(mut options) = self.create_options.clone() else {
            return;
        };
        if options.is_s3() {
            if let Some(estimate) = options.s3_estimate.take() {
                self.start(Action::TransferS3 { options, estimate }, window, cx);
            } else {
                self.estimate_s3_creation(window, cx);
            }
            return;
        }
        self.choose_destination(options, window, cx);
    }

    fn choose_destination(
        &mut self,
        options: CreateOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = Some(Busy::Choosing);
        cx.notify();
        let directory = destination_directory(&options.source);
        let suggested = suggested_archive_name(&options.source);
        let choice = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |view, cx| {
            let answer = choice.await;
            let _ = view.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(path))) => {
                    let destination = archive_destination(path);
                    this.run(Request::Create { options }, destination, window, cx);
                }
                Ok(Ok(None)) => {
                    this.busy = None;
                    cx.notify();
                }
                _ => {
                    this.busy = None;
                    if let Some(options) = &mut this.create_options {
                        options.error = Some("Could not select a local path. Try again.".into());
                    } else {
                        this.notice = Some("Could not select a local path. Try again.".into());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        self.busy = Some(Busy::Choosing);
        cx.notify();
        let open = matches!(request, Request::Open);
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: open,
            directories: !open,
            multiple: false,
            prompt: Some(if open { "Open" } else { "Extract here" }.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let answer = choice.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match &answer {
                    Ok(Ok(Some(paths))) if let [path] = paths.as_slice() => {
                        this.run(request, path.clone(), window, cx)
                    }
                    Ok(Ok(None)) => {}
                    _ => this.notice = Some("Could not select a local path. Try again.".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        let generation = self.next_jobs_generation;
        self.next_jobs_generation = self.next_jobs_generation.wrapping_add(1);
        self.jobs = Some(JobsView {
            generation,
            refresh_seq: 0,
            jobs: Vec::new(),
            s3_jobs: Vec::new(),
            loaded: false,
            load_error: None,
            action_error: None,
            pending: None,
        });
        self.focus.focus(window, cx);
        cx.notify();
        self.refresh_jobs(generation, cx);
        self.watch_jobs(generation, cx);
    }

    fn close_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .jobs
            .as_ref()
            .is_some_and(|panel| panel.pending.is_some())
        {
            return;
        }
        self.jobs = None;
        if self.browser.is_some() {
            self.filter.update(cx, |filter, cx| {
                filter.focus(window, cx);
            });
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn refresh_jobs(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.jobs else {
            return;
        };
        if panel.generation != generation {
            return;
        }
        panel.refresh_seq = panel.refresh_seq.wrapping_add(1);
        let refresh_seq = panel.refresh_seq;
        let dir = self.jobs_dir.clone();
        let task = cx.background_spawn(async move { list_jobs(dir) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let Some(panel) = &mut this.jobs else {
                    return;
                };
                if panel.generation != generation || panel.refresh_seq != refresh_seq {
                    return;
                }
                match result {
                    Ok((jobs, s3_jobs)) => {
                        let changed = !panel.loaded
                            || panel.load_error.is_some()
                            || !same_jobs(&panel.jobs, &jobs)
                            || !same_upload_jobs(&panel.s3_jobs, &s3_jobs);
                        panel.jobs = jobs;
                        panel.s3_jobs = s3_jobs;
                        panel.load_error = None;
                        panel.loaded = true;
                        if changed {
                            cx.notify();
                        }
                    }
                    Err(error) => {
                        let message = errors::explain(error);
                        let changed =
                            !panel.loaded || panel.load_error.as_deref() != Some(&message);
                        panel.load_error = Some(message);
                        panel.loaded = true;
                        if changed {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn watch_jobs(&self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            if cx.is_test() {
                return;
            }
            while let Some(active) = view
                .update(cx, |this, _| {
                    if this
                        .jobs
                        .as_ref()
                        .is_none_or(|panel| panel.generation != generation)
                        || this.jobs_dir.is_none()
                    {
                        return None;
                    }
                    let running = this.jobs.as_ref().is_some_and(|panel| {
                        panel.jobs.iter().any(|job| job.running)
                            || panel.s3_jobs.iter().any(|job| job.running)
                    });
                    Some(running || !this.resuming_jobs.is_empty())
                })
                .ok()
                .flatten()
            {
                let delay = if active { 250 } else { 1000 };
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
                let keep = view
                    .update(cx, |this, cx| {
                        if this
                            .jobs
                            .as_ref()
                            .is_none_or(|panel| panel.generation != generation)
                            || this.jobs_dir.is_none()
                        {
                            return false;
                        }
                        this.refresh_jobs(generation, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn job_action(&mut self, id: String, action: JobAction, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.jobs else {
            return;
        };
        if panel.pending.is_some()
            || (matches!(action, JobAction::Cancel) && self.resuming_jobs.contains_key(&id))
        {
            return;
        }
        let generation = panel.generation;
        panel.pending = Some(id.clone());
        panel.action_error = None;
        cx.notify();
        let dir = self.jobs_dir.clone();
        let factory = self.s3_factory();
        let task_id = id.clone();
        let task = cx.background_spawn(async move {
            if PackJobs::is_pack_id(&task_id) {
                let store = jobs_store(dir)?;
                match action {
                    JobAction::Pause => store.pause(&task_id),
                    JobAction::Cancel => store.cancel(&task_id),
                }
            } else {
                let store = upload_store(dir)?;
                match action {
                    JobAction::Pause => store.pause(&task_id),
                    JobAction::Cancel => {
                        let aws = store.status(&task_id)?.aws;
                        let client = make_s3_client(&factory, aws)?;
                        store.cancel(&task_id, &client)
                    }
                }
            }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let failure = match result {
                    Ok(()) => None,
                    Err(error) => Some(errors::explain(error)),
                };
                if let Some(panel) = &mut this.jobs {
                    if panel.generation != generation {
                        return;
                    }
                    panel.pending = None;
                    if let Some(error) = failure {
                        panel.action_error = Some(error);
                    }
                    let generation = panel.generation;
                    cx.notify();
                    this.refresh_jobs(generation, cx);
                } else if let Some(error) = failure {
                    this.notice = Some(error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn resume_job(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.jobs else {
            return;
        };
        if panel.pending.is_some() || self.resuming_jobs.contains_key(&id) {
            return;
        }
        panel.action_error = None;
        let token = CancellationToken::default();
        self.resuming_jobs.insert(id.clone(), token.clone());
        cx.notify();
        let dir = self.jobs_dir.clone();
        let factory = self.s3_factory();
        let task_id = id.clone();
        let local = PackJobs::is_pack_id(&id);
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut ignore = |_| {};
                    let mut ctx = OperationContext {
                        cancellation: token,
                        on_progress: &mut ignore,
                    };
                    if local {
                        let store = jobs_store(dir)?;
                        store.resume(&task_id, &mut ctx).map(Resumed::Local)
                    } else {
                        let store = upload_store(dir)?;
                        let aws = store.status(&task_id)?.aws;
                        ctx.cancellation.check()?;
                        let client = make_s3_client(&factory, aws)?;
                        store
                            .resume(&task_id, &client, &mut ctx)
                            .map(Resumed::Upload)
                    }
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.resuming_jobs.remove(&id);
                let outcome = match result {
                    Ok(Resumed::Local(report)) => JobOutcome::Completed(report.entries),
                    Ok(Resumed::Upload(report)) => JobOutcome::CompletedUpload {
                        sent_bytes: report.sent_bytes,
                        reused_bytes: report.reused_bytes,
                    },
                    Err(error)
                        if error.kind() == gaga_app::ErrorKind::Cancelled
                            && error.operation() == "packing paused" =>
                    {
                        JobOutcome::Paused
                    }
                    Err(error)
                        if error.kind() == gaga_app::ErrorKind::Cancelled
                            && error.operation() == "upload paused" =>
                    {
                        JobOutcome::UploadPaused
                    }
                    Err(error) => JobOutcome::Failed(errors::explain(error)),
                };
                if this.jobs.is_some() {
                    if let Some(panel) = &mut this.jobs
                        && let Some(error) = outcome.action_error()
                    {
                        panel.action_error = Some(error);
                    }
                    let generation = this.jobs.as_ref().map(|panel| panel.generation);
                    if let Some(generation) = generation {
                        cx.notify();
                        this.refresh_jobs(generation, cx);
                    }
                } else {
                    this.notice = Some(outcome.notice(&id));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn pause_or_cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(Busy::Estimating { token }) = &self.busy {
            token.cancel();
            cx.notify();
            return;
        }
        let (token, job_id, pause_requested) = match &self.busy {
            Some(Busy::Running {
                token,
                job_id,
                pause_requested,
                ..
            }) => (token.clone(), job_id.clone(), *pause_requested),
            _ => return,
        };
        if pause_requested || token.check().is_err() {
            return;
        }
        if let Some(job_id) = job_id {
            if let Some(Busy::Running {
                pause_requested, ..
            }) = &mut self.busy
            {
                *pause_requested = true;
            }
            cx.notify();
            let dir = self.jobs_dir.clone();
            let expected_id = job_id.clone();
            let task = cx.background_spawn(async move {
                if PackJobs::is_pack_id(&job_id) {
                    jobs_store(dir)?.pause(&job_id)
                } else {
                    upload_store(dir)?.pause(&job_id)
                }
            });
            cx.spawn(async move |view, cx| {
                let result = task.await;
                if let Err(error) = result {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(Busy::Running {
                            job_id: Some(active),
                            pause_requested,
                            ..
                        }) = &mut this.busy
                            && *active == expected_id
                            && *pause_requested
                        {
                            *pause_requested = false;
                            this.notice = Some(errors::explain(error));
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        } else {
            token.cancel();
            cx.notify();
        }
    }

    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        if let [path] = paths.paths() {
            let path: PathBuf = path.components().collect();
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => {
                    self.show_source(path, ArchiveMode::LocalPack, window, cx);
                }
                Ok(meta) if !meta.is_file() => {
                    self.notice = Some("Links and special files are not supported.".into());
                    cx.notify();
                }
                _ => self.run(Request::Open, path, window, cx),
            }
        } else {
            self.notice = Some("Drop one archive, index, or folder.".into());
            cx.notify();
        }
    }

    fn run(
        &mut self,
        request: Request,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start(Action::from_local(request, path), window, cx);
    }

    fn run_s3(&mut self, location: S3Location, window: &mut Window, cx: &mut Context<Self>) {
        self.start(Action::OpenS3(location), window, cx);
    }

    fn start(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let s3_open = matches!(&action, Action::OpenS3(_));
        let index_aws = match &action {
            Action::OpenS3(location) => Some(location.aws.clone()),
            Action::TransferS3 { estimate, .. } => Some(estimate.target.aws.clone()),
            _ => None,
        };
        let version = self.s3_version.read(cx).value().trim().to_owned();
        let closing_creation = self.create_options.is_some();
        let token = CancellationToken::default();
        self.notice = None;
        self.create_options = None;
        let progress = Arc::new(Mutex::new(OperationProgress::default()));
        let done = Arc::new(AtomicBool::new(false));
        let resumable_create = matches!(
            &action,
            Action::Create { options, .. } | Action::TransferS3 { options, .. } if options.resumable
        );
        let uploading =
            matches!(&action, Action::TransferS3 { options, .. } if options.is_upload());
        let activity = if uploading {
            "Upload"
        } else {
            "Archive creation"
        };
        let label = if uploading {
            if resumable_create {
                "Verifying archive…"
            } else {
                "Uploading archive…"
            }
        } else if resumable_create {
            "Preparing archive…"
        } else {
            match &action {
                Action::Open(_) | Action::OpenS3(_) => "Reading index…",
                Action::Extract { .. } => "Extracting…",
                Action::Create { .. } | Action::TransferS3 { .. } => "Creating archive…",
            }
        };
        self.busy = Some(Busy::Running {
            label,
            token: token.clone(),
            progress: OperationProgress::default(),
            show_bytes: !matches!(&action, Action::Open(_) | Action::OpenS3(_)),
            job_id: None,
            pause_requested: false,
        });
        if s3_open || closing_creation {
            self.focus.focus(window, cx);
        }
        cx.notify();
        let poll_progress = Arc::clone(&progress);
        let poll_done = Arc::clone(&done);
        cx.spawn_in(window, async move |view, cx| {
            if cx.is_test() {
                return;
            }
            loop {
                if poll_done.load(Ordering::Relaxed) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                if poll_done.load(Ordering::Relaxed) {
                    break;
                }
                let latest = poll_progress.lock().map(|value| *value).unwrap_or_default();
                let _ = view.update_in(cx, |this, _, cx| {
                    if let Some(Busy::Running { progress, .. }) = &mut this.busy
                        && *progress != latest
                    {
                        *progress = latest;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        let jobs_dir = self.jobs_dir.clone();
        let factory = self.s3_factory();
        cx.spawn_in(window, async move |view, cx| {
            let result: gaga_app::Result<Outcome> = match action {
                Action::Open(path) => {
                    let task_token = token.clone();
                    let task_progress = Arc::clone(&progress);
                    let task = cx.background_spawn(async move {
                        let mut report = move |value: OperationProgress| {
                            if let Ok(mut stored) = task_progress.lock() {
                                *stored = value;
                            }
                        };
                        let ctx = &mut OperationContext {
                            cancellation: task_token,
                            on_progress: &mut report,
                        };
                        Browser::open(path, ctx).map(|browser| Outcome::Opened(Arc::new(browser)))
                    });
                    task.await
                }
                Action::OpenS3(location) => {
                    let S3Location { uri, aws } = location;
                    let task_token = token.clone();
                    let task_progress = Arc::clone(&progress);
                    let task = cx.background_spawn(async move {
                        let mut report = move |value: OperationProgress| {
                            if let Ok(mut stored) = task_progress.lock() {
                                *stored = value;
                            }
                        };
                        let ctx = &mut OperationContext {
                            cancellation: task_token,
                            on_progress: &mut report,
                        };
                        let browser = Browser::open_s3(
                            &uri,
                            (!version.is_empty()).then_some(version.as_str()),
                            || make_s3_client(&factory, aws),
                            ctx,
                        );
                        browser.map(|browser| Outcome::Opened(Arc::new(browser)))
                    });
                    task.await
                }
                Action::Extract {
                    browser,
                    path,
                    ids,
                    folders,
                } => {
                    let task_token = token.clone();
                    let task_progress = Arc::clone(&progress);
                    let count = ids.len();
                    let task = cx.background_spawn(async move {
                        let mut report = move |value: OperationProgress| {
                            if let Ok(mut stored) = task_progress.lock() {
                                *stored = value;
                            }
                        };
                        let ctx = &mut OperationContext {
                            cancellation: task_token,
                            on_progress: &mut report,
                        };
                        browser
                            .extract_ids(ids, &path, ctx)
                            .map(|_| Outcome::Extracted { count, folders })
                    });
                    task.await
                }
                Action::Create {
                    options,
                    destination: path,
                } if options.resumable => {
                    let CreateOptions {
                        source,
                        compression,
                        external_index,
                        ..
                    } = options;
                    let mut pack = PackOptions::new(source, &path);
                    pack.compression = compression;
                    pack.create_external_index = external_index;
                    let create_token = token.clone();
                    let create_progress = Arc::clone(&progress);
                    let create_dir = jobs_dir.clone();
                    let created = cx
                        .background_spawn(async move {
                            let store = jobs_store(create_dir)?;
                            let mut report = move |value: OperationProgress| {
                                if let Ok(mut stored) = create_progress.lock() {
                                    *stored = value;
                                }
                            };
                            let ctx = &mut OperationContext {
                                cancellation: create_token,
                                on_progress: &mut report,
                            };
                            store.create_pack(&pack, ctx)
                        })
                        .await;
                    match created {
                        Ok(job_id) => {
                            let active_id = job_id.clone();
                            let _ = view.update_in(cx, |this, _, cx| {
                                if let Some(Busy::Running {
                                    label,
                                    job_id: active,
                                    ..
                                }) = &mut this.busy
                                {
                                    *label = "Creating archive…";
                                    *active = Some(active_id);
                                    cx.notify();
                                }
                            });
                            let resume_token = token.clone();
                            let resume_progress = Arc::clone(&progress);
                            let resume_dir = jobs_dir.clone();
                            let resume_id = job_id.clone();
                            let resumed = cx
                                .background_spawn(async move {
                                    let store = jobs_store(resume_dir)?;
                                    let mut report = move |value: OperationProgress| {
                                        if let Ok(mut stored) = resume_progress.lock() {
                                            *stored = value;
                                        }
                                    };
                                    let ctx = &mut OperationContext {
                                        cancellation: resume_token,
                                        on_progress: &mut report,
                                    };
                                    store.resume(&resume_id, ctx)
                                })
                                .await;
                            match resumed {
                                Ok(report) => {
                                    let mut ignore = |_| {};
                                    let mut open_ctx = OperationContext {
                                        cancellation: token.clone(),
                                        on_progress: &mut ignore,
                                    };
                                    let browser =
                                        Browser::open(path.clone(), &mut open_ctx).map(Arc::new);
                                    Ok(Outcome::Created {
                                        destination: path,
                                        report,
                                        browser,
                                    })
                                }
                                Err(error)
                                    if error.operation() == "packing paused"
                                        || (error.kind() == gaga_app::ErrorKind::Cancelled
                                            && gaga_app::JobFailure::from_error(&error).is_none()) =>
                                {
                                    Ok(Outcome::CreatePaused { destination: path, job_id })
                                }
                                Err(error) => Ok(Outcome::CreateJobError {
                                    destination: path,
                                    job_id,
                                    error,
                                }),
                            }
                        }
                        Err(error)
                            if error.kind() == gaga_app::ErrorKind::Cancelled
                                && gaga_app::JobFailure::from_error(&error).is_none() =>
                        {
                            Ok(Outcome::CreateStoppedBeforeJob)
                        }
                        Err(error) => Err(error),
                    }
                }
                Action::TransferS3 { options, estimate } => {
                    let CreateOptions {
                        source,
                        compression,
                        resumable,
                        ..
                    } = options;
                    let S3Location { uri, aws } = estimate.target;
                    let index = estimate.index;
                    let upload_source = estimate.upload_source;
                    let storage_class = estimate.storage_class;
                    let archive_name = browser::s3_name(&uri);
                    let index_name = browser::s3_name(&index);
                    if resumable {
                        let create_token = token.clone();
                        let create_dir = jobs_dir.clone();
                        let create_factory = factory.clone();
                        let create_aws = aws.clone();
                        let create_uri = uri.clone();
                        let created = cx
                            .background_spawn(async move {
                                create_token.check()?;
                                let client = make_s3_client(&create_factory, create_aws.clone())?;
                                create_token.check()?;
                                let store = upload_store(create_dir)?;
                                let mut ignore = |_| {};
                                let ctx = &mut OperationContext {
                                    cancellation: create_token,
                                    on_progress: &mut ignore,
                                };
                                let job_id = if let Some(pin) = upload_source {
                                    store.create_upload_checked(
                                        &client,
                                        source,
                                        create_uri,
                                        UploadJobOptions {
                                            storage_class,
                                            aws: create_aws,
                                            ..Default::default()
                                        },
                                        Some(&pin),
                                        ctx,
                                    )?
                                } else {
                                    let mut pack = PackOptions::s3(source, create_uri);
                                    pack.compression = compression;
                                    store.create_pack(
                                        &client,
                                        &pack,
                                        TransferOptions { storage_class, ..Default::default() },
                                        create_aws,
                                        ctx,
                                    )?
                                };
                                Ok::<_, gaga_app::Error>((job_id, client))
                            })
                            .await;
                        match created {
                            Ok((job_id, client)) => {
                                let active_id = job_id.clone();
                                let _ = view.update_in(cx, |this, _, cx| {
                                    if let Some(Busy::Running {
                                        label,
                                        job_id: active,
                                        ..
                                    }) = &mut this.busy
                                    {
                                        *label = if uploading {
                                            "Uploading archive…"
                                        } else {
                                            "Creating archive…"
                                        };
                                        *active = Some(active_id);
                                        cx.notify();
                                    }
                                });
                                let resume_token = token.clone();
                                let resume_progress = Arc::clone(&progress);
                                let resume_dir = jobs_dir.clone();
                                let resume_id = job_id.clone();
                                let open_target = if storage_class == ArchiveClass::DeepArchive {
                                    index.clone()
                                } else {
                                    uri.clone()
                                };
                                let resumed = cx
                                    .background_spawn(async move {
                                        let store = upload_store(resume_dir)?;
                                        let mut report = move |value: OperationProgress| {
                                            if let Ok(mut stored) = resume_progress.lock() {
                                                *stored = value;
                                            }
                                        };
                                        let ctx = &mut OperationContext {
                                            cancellation: resume_token.clone(),
                                            on_progress: &mut report,
                                        };
                                        let report = store.resume(&resume_id, &client, ctx)?;
                                        Ok::<_, gaga_app::Error>((report, client))
                                    })
                                    .await;
                                match resumed {
                                    Ok((_report, client)) => {
                                        if let Ok(mut stored) = progress.lock() {
                                            *stored = OperationProgress::default();
                                        }
                                        let _ = view.update_in(cx, |this, _, cx| {
                                            if let Some(Busy::Running {
                                                label,
                                                job_id,
                                                show_bytes,
                                                pause_requested,
                                                progress,
                                                ..
                                            }) = &mut this.busy
                                            {
                                                *label = "Reading index…";
                                                *job_id = None;
                                                *show_bytes = false;
                                                *pause_requested = false;
                                                *progress = OperationProgress::default();
                                                cx.notify();
                                            }
                                        });
                                        let open_token = token.clone();
                                        let open_progress = Arc::clone(&progress);
                                        let browser = cx
                                            .background_spawn(async move {
                                                let mut report = move |value: OperationProgress| {
                                                    if let Ok(mut stored) = open_progress.lock() {
                                                        *stored = value;
                                                    }
                                                };
                                                let mut open_ctx = OperationContext {
                                                    cancellation: open_token,
                                                    on_progress: &mut report,
                                                };
                                                Browser::open_s3_with(
                                                    &client,
                                                    &open_target,
                                                    &mut open_ctx,
                                                )
                                                .map(Arc::new)
                                            })
                                            .await;
                                        Ok(Outcome::CreatedS3 {
                                            archive: archive_name,
                                            index: index_name,
                                            storage_class,
                                            report: None,
                                            browser,
                                        })
                                    }
                                    Err(error)
                                        if error.operation() == "upload paused"
                                            || (error.kind() == gaga_app::ErrorKind::Cancelled
                                                && gaga_app::JobFailure::from_error(&error)
                                                    .is_none()) =>
                                    {
                                        Ok(Outcome::CreateS3Paused {
                                            archive: archive_name,
                                            job_id,
                                        })
                                    }
                                    Err(error) => Ok(Outcome::CreateS3JobError {
                                        archive: archive_name,
                                        job_id,
                                        error,
                                    }),
                                }
                            }
                            Err(error)
                                if error.kind() == gaga_app::ErrorKind::Cancelled
                                    && gaga_app::JobFailure::from_error(&error).is_none() =>
                            {
                                Ok(Outcome::CreateStoppedBeforeJob)
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        let open_target = if storage_class == ArchiveClass::DeepArchive {
                            index.clone()
                        } else {
                            uri.clone()
                        };
                        let task_token = token.clone();
                        let task_progress = Arc::clone(&progress);
                        let task = cx.background_spawn(async move {
                            task_token.check()?;
                            let client = make_s3_client(&factory, aws)?;
                            task_token.check()?;
                            let mut report = move |value: OperationProgress| {
                                if let Ok(mut stored) = task_progress.lock() {
                                    *stored = value;
                                }
                            };
                            let ctx = &mut OperationContext {
                                cancellation: task_token.clone(),
                                on_progress: &mut report,
                            };
                            let settings = TransferOptions { storage_class, ..Default::default() };
                            let transfer = if let Some(pin) = upload_source {
                                let transfer = client.upload(
                                    source, uri.clone(), settings, Default::default(), ctx,
                                )?;
                                transfer.check_upload_source(&pin)?;
                                transfer
                            } else {
                                let mut pack = PackOptions::s3(source, uri.clone());
                                pack.compression = compression;
                                client.pack(&pack, settings, ctx)?
                            };
                            let job_dir = transfer.plan().job_dir.clone();
                            let stage = browser::s3_name(&transfer.plan().stage);
                            let outcome = match transfer.execute(ctx) {
                                Ok(outcome) => outcome,
                                Err(error) => {
                                    if job_dir.join("pending").exists() {
                                        return Ok(Outcome::CreateS3Incomplete {
                                            archive: browser::s3_name(&uri),
                                            error,
                                            job_dir,
                                            stage,
                                        });
                                    }
                                    return Err(error);
                                }
                            };
                            let mut ignore = |_| {};
                            let mut open_ctx = OperationContext {
                                cancellation: task_token,
                                on_progress: &mut ignore,
                            };
                            let browser =
                                Browser::open_s3_with(&client, &open_target, &mut open_ctx)
                                    .map(Arc::new);
                            Ok(Outcome::CreatedS3 {
                                archive: browser::s3_name(&uri),
                                index: browser::s3_name(&index),
                                storage_class,
                                report: Some(outcome.archive),
                                browser,
                            })
                        });
                        task.await
                    }
                }
                Action::Create {
                    options,
                    destination: path,
                } => {
                    let CreateOptions {
                        source,
                        compression,
                        external_index,
                        ..
                    } = options;
                    let mut pack = PackOptions::new(source, &path);
                    pack.compression = compression;
                    pack.create_external_index = external_index;
                    let task_token = token.clone();
                    let task_progress = Arc::clone(&progress);
                    let task = cx.background_spawn(async move {
                        let mut report = move |value: OperationProgress| {
                            if let Ok(mut stored) = task_progress.lock() {
                                *stored = value;
                            }
                        };
                        let ctx = &mut OperationContext {
                            cancellation: task_token,
                            on_progress: &mut report,
                        };
                        let open_token = ctx.cancellation.clone();
                        let report = gaga_app::pack(&pack, ctx)?;
                        let mut ignore = |_| {};
                        let mut open_ctx = OperationContext {
                            cancellation: open_token,
                            on_progress: &mut ignore,
                        };
                        let browser = Browser::open(path.clone(), &mut open_ctx).map(Arc::new);
                        Ok(Outcome::Created {
                            destination: path,
                            report,
                            browser,
                        })
                    });
                    task.await
                }
            };
            done.store(true, Ordering::Relaxed);
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(Outcome::Opened(browser)) => {
                        this.show_browser(browser, index_aws, Vec::new(), window, cx);
                    }
                    Ok(Outcome::Extracted { count, folders }) => {
                        let files = count - folders;
                        this.notice = Some(if count == 1 {
                            if folders == 1 {
                                "Folder extracted.".into()
                            } else {
                                "File extracted and verified.".into()
                            }
                        } else if folders == 0 {
                            format!("{count} files extracted and verified.")
                        } else if files == 0 {
                            format!("{count} folders extracted and verified.")
                        } else {
                            format!("{count} items extracted and verified.")
                        });
                    }
                    Ok(Outcome::Created {
                        destination,
                        report,
                        browser,
                    }) => {
                        let name = destination
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy();
                        let noun = if report.entries == 1 { "item" } else { "items" };
                        let mut notice = format!(
                            "Created {name} · {} {noun} · {}.",
                            report.entries,
                            view::bytes(report.archive_size)
                        );
                        match browser {
                            Ok(browser) => {
                                this.show_browser(browser, index_aws, Vec::new(), window, cx);
                            }
                            Err(error) => {
                                notice.push_str(&format!(
                                    " Could not open it: {}",
                                    errors::explain(error)
                                ));
                                if this.browser.is_some() {
                                    this.filter.update(cx, |filter, cx| {
                                        filter.focus(window, cx);
                                    });
                                } else {
                                    this.focus.focus(window, cx);
                                }
                            }
                        }
                        this.notice = Some(notice);
                    }
                    Ok(Outcome::CreatePaused {
                        destination,
                        job_id,
                    }) => {
                        let name = destination.file_name().unwrap_or_default().to_string_lossy();
                        let shortcut = if cfg!(target_os = "macos") {
                            "⌘J"
                        } else {
                            "Ctrl+J"
                        };
                        this.notice = Some(format!(
                            "Archive creation for {name} stopped. Continue job {job_id} from Jobs ({shortcut})."
                        ));
                    }
                    Ok(Outcome::CreateStoppedBeforeJob) => {
                        this.notice = Some(
                            format!("{activity} stopped before a resumable job was created."),
                        );
                    }
                    Ok(Outcome::CreateJobError {
                        destination,
                        job_id,
                        error,
                    }) => {
                        let name = destination.file_name().unwrap_or_default().to_string_lossy();
                        let reason = errors::explain(error);
                        this.notice = Some(create_job_error_notice(activity, &name, &job_id, &reason));
                    }
                    Ok(Outcome::CreatedS3 {
                        archive,
                        index,
                        storage_class,
                        report,
                        browser,
                    }) => {
                        let (entries, size) = match (&browser, &report) {
                            (Ok(browser), _) => (
                                browser.report.info.entry_count,
                                browser.report.info.archive_size,
                            ),
                            (Err(_), Some(report)) => (report.entries, report.archive_size),
                            (Err(_), None) => (0, 0),
                        };
                        let noun = if entries == 1 { "item" } else { "items" };
                        let class = view::archive_class_label(storage_class);
                        let verb = if uploading { "Uploaded" } else { "Created" };
                        let mut notice = if entries == 0 && size == 0 {
                            format!("{verb} {archive} · {class}.")
                        } else {
                            format!(
                                "{verb} {archive} · {entries} {noun} · {} · {class}.",
                                view::bytes(size)
                            )
                        };
                        match browser {
                            Ok(browser) => {
                                if storage_class == ArchiveClass::DeepArchive {
                                    notice.push_str(&format!(
                                        " Opened the .ggi index at {index} for browsing."
                                    ));
                                }
                                this.show_browser(browser, index_aws, Vec::new(), window, cx);
                            }
                            Err(error) => {
                                if storage_class == ArchiveClass::DeepArchive {
                                    notice.push_str(&format!(
                                        " Could not open its .ggi index at {index}: {}",
                                        errors::explain(error)
                                    ));
                                } else {
                                    notice.push_str(&format!(
                                        " Could not open it: {}",
                                        errors::explain(error)
                                    ));
                                }
                                if this.browser.is_some() {
                                    this.filter.update(cx, |filter, cx| {
                                        filter.focus(window, cx);
                                    });
                                } else {
                                    this.focus.focus(window, cx);
                                }
                            }
                        }
                        this.notice = Some(notice);
                    }
                    Ok(Outcome::CreateS3Paused { archive, job_id }) => {
                        let shortcut = if cfg!(target_os = "macos") {
                            "⌘J"
                        } else {
                            "Ctrl+J"
                        };
                        this.notice = Some(format!(
                            "{activity} for {archive} stopped. Continue job {job_id} from Jobs ({shortcut})."
                        ));
                    }
                    Ok(Outcome::CreateS3JobError {
                        archive,
                        job_id,
                        error,
                    }) => {
                        let reason = errors::explain(error);
                        this.notice =
                            Some(create_job_error_notice(activity, &archive, &job_id, &reason));
                    }
                    Ok(Outcome::CreateS3Incomplete {
                        archive,
                        error,
                        job_dir,
                        stage,
                    }) => {
                        let reason = errors::explain(error).trim_end_matches('.').to_owned();
                        this.notice = Some(format!(
                            "{activity} for {archive} stopped after publication started: {reason}. Check S3 before restarting. Recovery data remains at {} and staging key {stage}.",
                            job_dir.display()
                        ));
                        if this.browser.is_some() {
                            this.filter.update(cx, |filter, cx| {
                                filter.focus(window, cx);
                            });
                        } else {
                            this.focus.focus(window, cx);
                        }
                    }
                    Err(error) => {
                        let message = errors::explain(error);
                        if s3_open {
                            if let Some(panel) = &mut this.s3_open {
                                panel.error = Some(message);
                            }
                            if this.s3_open.as_ref().is_some_and(|panel| panel.folder.is_some()) {
                                this.focus.focus(window, cx);
                            } else {
                                this.s3_uri.update(cx, |input, cx| input.focus(window, cx));
                            }
                        } else {
                            this.notice = Some(message);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if self.busy.is_some() {
            if key.key == "escape" {
                self.pause_or_cancel(cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(dialog) = &self.locations.dialog {
            if key.modifiers.modified() || self.locations.name.read(cx).is_composing() {
                return;
            }
            match key.key.as_str() {
                "escape" => self.close_locations(window, cx),
                "enter" if dialog.saving.is_some() => self.change_location(None, window, cx),
                _ => return,
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(step) = self.s3_open.as_ref().and_then(|panel| panel.setup.as_ref()) {
            let fields = [&self.s3_uri, &self.s3_profile, &self.s3_region];
            if key.modifiers.modified()
                || fields.iter().any(|field| field.read(cx).is_composing())
                || self.setup_confirmation.read(cx).is_composing()
            {
                return;
            }
            match key.key.as_str() {
                "escape" => self.back_from_setup(window, cx),
                "enter"
                    if matches!(step, setup::Wizard::Form(_))
                        && fields
                            .iter()
                            .any(|field| field.read(cx).focus_handle(cx).is_focused(window)) =>
                {
                    self.inspect_setup(window, cx);
                }
                _ => return,
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(folder) = self
            .s3_open
            .as_ref()
            .and_then(|panel| panel.folder.as_ref())
        {
            if key.modifiers.modified() {
                return;
            }
            match key.key.as_str() {
                "escape" => self.edit_folder(window, cx),
                "up" | "down" => self.move_folder_cursor(key.key == "down", cx),
                "enter" => self.activate_folder_row(window, cx),
                "pageup" => self.browse_page(-1, window, cx),
                "pagedown" => self.browse_page(1, window, cx),
                "backspace" => {
                    if let Some(parent) = folder.parent() {
                        self.list_folder(parent, Vec::new(), window, cx);
                    }
                }
                _ => return,
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.restores.panel.is_some() {
            if !key.modifiers.modified() && key.key == "escape" {
                self.close_restore(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if self.jobs.is_some() {
            if !key.modifiers.modified() && key.key == "escape" {
                self.close_jobs(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if self.create_options.is_some() {
            let composing = [
                &self.create_s3_uri,
                &self.create_s3_profile,
                &self.create_s3_region,
            ]
            .iter()
            .any(|input| input.read(cx).is_composing());
            if composing {
                return;
            }
            let plain = !key.modifiers.modified();
            if plain && key.key == "escape" {
                self.cancel_creation(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            } else if plain && key.key == "enter" {
                self.start_creation(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if self.s3_open.is_some() {
            let mut composing = false;
            let mut editing = false;
            for input in [
                &self.s3_uri,
                &self.s3_profile,
                &self.s3_region,
                &self.s3_version,
            ] {
                let input = input.read(cx);
                composing |= input.is_composing();
                editing |= input.focus_handle(cx).is_focused(window);
            }
            if composing {
                return;
            }
            let plain = !key.modifiers.modified();
            if plain && key.key == "escape" {
                self.close_s3_panel(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            } else if plain && key.key == "enter" && editing {
                self.submit_s3(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        let filter = self.filter.read(cx);
        let typing = filter.focus_handle(cx).is_focused(window);
        if typing && filter.is_composing() {
            return;
        }
        let plain = !key.modifiers.modified();
        let shift_only = key.modifiers.shift && key.modifiers.number_of_modifiers() == 1;
        let secondary_only =
            key.modifiers.secondary(cx) && key.modifiers.number_of_modifiers() == 1;
        let last = self.page.rows.len().saturating_sub(1);
        match key.key.as_str() {
            "enter" | "down" if typing && plain => {
                self.checked.clear();
                self.anchor = None;
                self.select(0, window, cx);
            }
            _ if !self.focus.is_focused(window) => return,
            "escape" if plain && !self.checked.is_empty() => {
                self.checked.clear();
                self.anchor = self.page.rows.get(self.selected).map(|row| row.id);
                cx.notify();
            }
            "space" if plain => self.toggle_entry(self.selected, window, cx),
            "a" if secondary_only => self.select_all_page(window, cx),
            "up" if shift_only => {
                self.extend_selection(self.selected.saturating_sub(1), window, cx)
            }
            "down" if shift_only => {
                self.extend_selection((self.selected + 1).min(last), window, cx)
            }
            "home" if shift_only => self.extend_selection(0, window, cx),
            "end" if shift_only => self.extend_selection(last, window, cx),
            "up" if plain => self.select(self.selected.saturating_sub(1), window, cx),
            "down" if plain => self.select((self.selected + 1).min(last), window, cx),
            "home" if plain => self.select(0, window, cx),
            "end" if plain => self.select(last, window, cx),
            "pageup" if plain => self.turn_page(false, window, cx),
            "pagedown" if plain => self.turn_page(true, window, cx),
            "enter" if plain => self.extract(window, cx),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        match &self.busy {
            Some(Busy::Running { token, .. }) | Some(Busy::Estimating { token }) => token.cancel(),
            _ => {}
        }
        for token in self.resuming_jobs.values() {
            token.cancel();
        }
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            view::init_theme(cx);
            menu::init(cx);
            #[cfg(target_os = "macos")]
            macos::set_dock_icon();
            cx.activate(true);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1000.), px(680.)),
                    cx,
                ))),
                window_min_size: Some(size(px(680.), px(480.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Gagarchive".into()),
                    traffic_light_position: Some(point(px(16.), px(16.))),
                    ..gpui_kit::component::TitleBar::title_bar_options()
                }),
                ..gpui_kit::component::TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    let desktop = Desktop::new(window, cx);
                    desktop.load_restores(cx);
                    desktop
                })
            })
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests;
