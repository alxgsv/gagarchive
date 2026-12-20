//! User-named S3 locations, independent of job journals and restore bookmarks.
use super::{CreateOptions, Desktop, S3Location, browser, suggested_archive_name};
use gaga_app::s3::{AwsOptions, S3Uri};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Address {
    pub uri: String,
    pub profile: Option<String>,
    pub region: Option<String>,
    pub version: Option<String>,
}

impl Address {
    pub fn parse(uri: &str, profile: &str, region: &str, version: &str) -> Result<Self, String> {
        let uri: S3Uri = uri.trim().parse().map_err(|_| {
            "Enter an S3 location like s3://bucket/, s3://bucket/folder/ or s3://bucket/archive.gga."
        })?;
        let address = Self::from_uri(&uri, profile, region, version)?;
        if address.folder() {
            if address.version.is_some() {
                return Err("Clear the version ID to browse a bucket or folder.".into());
            }
            if uri.key().starts_with(".gaga/jobs/") {
                return Err("Choose a folder outside the temporary S3 staging area.".into());
            }
        } else {
            S3Location::parse(&address.uri, profile, region)
                .map_err(|_| "Use a folder ending in / or an object ending in .gga or .ggi.")?;
        }
        Ok(address)
    }

    pub fn parse_setup(uri: &str, profile: &str, region: &str) -> Result<Self, String> {
        let hint =
            "Enter a bucket like s3://bucket or a folder ending in / like s3://bucket/folder/.";
        let uri: S3Uri = uri.trim().parse().map_err(|_| hint)?;
        if !uri.key().is_empty() && !uri.key().ends_with('/') {
            return Err(hint.into());
        }
        uri.validate_setup_prefix().map_err(|_| {
            "Use a general purpose bucket or folder outside .gaga/jobs/ with room for archive names."
        })?;
        Self::from_uri(&uri, profile, region, "")
    }

    fn from_uri(uri: &S3Uri, profile: &str, region: &str, version: &str) -> Result<Self, String> {
        let optional = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        let address = Self {
            uri: browser::s3_name(uri),
            profile: optional(profile),
            region: optional(region),
            version: optional(version),
        };
        if [&address.profile, &address.region, &address.version]
            .into_iter()
            .flatten()
            .any(|s| s.len() > 1024 || s.contains(char::is_control))
            || address.uri.contains(char::is_control)
        {
            return Err("Use a single line for each S3 setting.".into());
        }
        Ok(address)
    }

    pub fn folder(&self) -> bool {
        self.uri.ends_with('/')
    }

    pub fn location(&self) -> S3Location {
        S3Location {
            uri: self.uri.parse().expect("validated S3 location"),
            aws: AwsOptions {
                profile: self.profile.clone(),
                region: self.region.clone(),
            },
        }
    }

    pub fn details(&self) -> String {
        let mut details = format!(
            "{} · {}",
            self.profile.as_deref().unwrap_or("Default profile"),
            self.region.as_deref().unwrap_or("Default region")
        );
        if let Some(version) = &self.version {
            details.push_str(&format!(" · Version {version}"));
        }
        details
    }

    fn destination(&self, options: &CreateOptions) -> Result<String, String> {
        if self.version.is_some() || (!self.folder() && !self.uri.ends_with(".gga")) {
            return Err("Choose a folder or an unversioned .gga destination.".into());
        }
        if self.folder() && !options.is_upload() {
            Ok(format!(
                "{}{}",
                self.uri,
                suggested_archive_name(&options.source)
            ))
        } else {
            Ok(self.uri.clone())
        }
    }
}

type Entries = BTreeMap<String, Address>;
const MAX_BYTES: u64 = 1 << 20;
const INVALID: &str = "Could not read saved locations. Check locations.json before saving changes.";

fn load(path: &Path) -> Result<Entries, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Entries::new()),
        Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {}
        _ => return Err(INVALID.into()),
    }
    let file = fs::File::open(path).map_err(|_| INVALID)?;
    let entries: Entries =
        serde_json::from_reader(io::BufReader::new(file)).map_err(|_| INVALID)?;
    for (name, address) in &entries {
        let parsed = Address::parse(
            &address.uri,
            address.profile.as_deref().unwrap_or_default(),
            address.region.as_deref().unwrap_or_default(),
            address.version.as_deref().unwrap_or_default(),
        );
        if !valid_name(name) || parsed.as_ref().ok() != Some(address) {
            return Err(INVALID.into());
        }
    }
    Ok(entries)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && name.len() <= 256 && !name.contains(char::is_control)
}

fn persist(path: &Path, previous: &Entries, next: &Entries) -> Result<(), String> {
    const WRITE: &str = "Could not write saved locations. Check your configuration directory.";
    let dir = path.parent().ok_or(WRITE)?;
    let mut builder = fs::DirBuilder::new();
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        builder.mode(0o700);
        options.mode(0o600);
    }
    builder.recursive(true).create(dir).map_err(|_| WRITE)?;
    let lock = options
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|_| WRITE)?;
    lock.try_lock()
        .map_err(|_| "Saved locations are busy. Try again.")?;
    if &load(path)? != previous {
        return Err("Saved locations changed. Reopen the list before editing.".into());
    }
    let temp = tempfile::NamedTempFile::new_in(dir).map_err(|_| WRITE)?;
    serde_json::to_writer_pretty(temp.as_file(), next).map_err(|_| WRITE)?;
    if temp.as_file().metadata().map_err(|_| WRITE)?.len() > MAX_BYTES {
        return Err("The list is full. Forget a location before saving another.".into());
    }
    temp.as_file().sync_all().map_err(|_| WRITE)?;
    temp.persist(path).map_err(|_| WRITE)?;
    Ok(())
}

pub(super) struct Dialog {
    pub entries: Entries,
    pub saving: Option<Address>,
    pub error: Option<String>,
    pub confirm: Option<String>,
}

pub(super) struct Locations {
    pub file: Option<PathBuf>,
    pub dialog: Option<Dialog>,
    pub name: Entity<InputState>,
}

impl Locations {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Location name"));
        cx.subscribe(&name, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(dialog) = &mut this.locations.dialog
                && dialog.saving.is_some()
            {
                dialog.confirm = None;
                dialog.error = None;
                cx.notify();
            }
        })
        .detach();
        Self {
            file: std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".config/gaga/locations.json")),
            dialog: None,
            name,
        }
    }
}

impl Desktop {
    pub(super) fn current_address(&self, cx: &App) -> Result<Address, String> {
        Address::parse(
            &self.s3_uri.read(cx).value(),
            &self.s3_profile.read(cx).value(),
            &self.s3_region.read(cx).value(),
            &self.s3_version.read(cx).value(),
        )
    }

    pub(super) fn set_address(
        &mut self,
        address: &Address,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (field, value) in [
            (&self.s3_uri, Some(address.uri.as_str())),
            (&self.s3_profile, address.profile.as_deref()),
            (&self.s3_region, address.region.as_deref()),
            (&self.s3_version, address.version.as_deref()),
        ] {
            field.update(cx, |input, cx| {
                input.set_value(value.unwrap_or_default().to_owned(), window, cx)
            });
        }
        if let Some(panel) = &mut self.s3_open {
            panel.error = None;
        }
    }

    pub(super) fn save_current_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.current_address(cx) {
            Ok(address) => self.location_dialog(Some(address), window, cx),
            Err(message) => {
                if let Some(panel) = &mut self.s3_open {
                    panel.error = Some(message);
                }
                cx.notify();
            }
        }
    }

    pub(super) fn location_dialog(
        &mut self,
        saving: Option<Address>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self
            .locations
            .file
            .as_deref()
            .ok_or_else(|| "Set HOME to use saved locations.".to_owned())
            .and_then(load);
        let (entries, error) = match result {
            Ok(entries) => (entries, None),
            Err(error) => (Entries::new(), Some(error)),
        };
        let saving = saving.filter(|_| error.is_none());
        if let Some(address) = &saving {
            let name = entries
                .iter()
                .find(|(_, value)| *value == address)
                .map(|(name, _)| name.clone())
                .unwrap_or_default();
            self.locations.name.update(cx, |field, cx| {
                field.set_value(name, window, cx);
                field.focus(window, cx);
            });
        } else {
            self.focus.focus(window, cx);
        }
        self.locations.dialog = Some(Dialog {
            saving,
            entries,
            error,
            confirm: None,
        });
        cx.notify();
    }

    pub(super) fn close_locations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.locations.dialog = None;
        if self.s3_open.as_ref().is_some_and(|panel| {
            panel.folder.is_some() || matches!(panel.setup, Some(super::setup::Wizard::Review(_)))
        }) {
            self.focus.focus(window, cx);
        } else {
            let field = if self.create_options.is_some() {
                &self.create_s3_uri
            } else {
                &self.s3_uri
            };
            field.update(cx, |field, cx| field.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn change_location(
        &mut self,
        forget: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &mut self.locations.dialog else {
            return;
        };
        let Some(path) = &self.locations.file else {
            return;
        };
        let name = forget
            .map(str::to_owned)
            .unwrap_or_else(|| self.locations.name.read(cx).value().trim().to_owned());
        if !valid_name(&name) {
            dialog.error = Some("Enter a name up to 256 bytes long.".into());
            cx.notify();
            return;
        }
        if dialog
            .entries
            .get(&name)
            .is_some_and(|old| Some(old) != dialog.saving.as_ref())
            && dialog.confirm.as_ref() != Some(&name)
        {
            dialog.error = None;
            dialog.confirm = Some(name);
            cx.notify();
            return;
        }
        let mut entries = dialog.entries.clone();
        if let Some(address) = &dialog.saving {
            entries.insert(name, address.clone());
        } else {
            entries.remove(&name);
        }
        match persist(path, &dialog.entries, &entries) {
            Ok(()) if forget.is_none() => self.close_locations(window, cx),
            Ok(()) => {
                dialog.entries = entries;
                dialog.confirm = None;
                dialog.error = None;
            }
            Err(error) => dialog.error = Some(error),
        }
        cx.notify();
    }

    pub(super) fn use_location(
        &mut self,
        address: &Address,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .s3_open
            .as_ref()
            .is_some_and(|panel| panel.setup.is_some())
            && !address.folder()
        {
            if let Some(dialog) = &mut self.locations.dialog {
                dialog.error = Some("Choose a bucket or folder for AWS setup.".into());
            }
            cx.notify();
            return;
        }
        if let Some(options) = &mut self.create_options {
            let uri = match address.destination(options) {
                Ok(uri) => uri,
                Err(message) => {
                    if let Some(dialog) = &mut self.locations.dialog {
                        dialog.error = Some(message);
                    }
                    cx.notify();
                    return;
                }
            };
            options.s3_estimate = None;
            options.error = None;
            for (field, value) in [
                (&self.create_s3_uri, Some(uri.as_str())),
                (&self.create_s3_profile, address.profile.as_deref()),
                (&self.create_s3_region, address.region.as_deref()),
            ] {
                field.update(cx, |input, cx| {
                    input.set_value(value.unwrap_or_default().to_owned(), window, cx)
                });
            }
        } else {
            self.set_address(address, window, cx);
            if let Some(panel) = &mut self.s3_open {
                panel.folder = None;
            }
        }
        self.close_locations(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Address, CreateOptions, load, persist};
    use std::fs;

    #[test]
    fn saved_addresses_preserve_literal_paths_and_restrict_writes() {
        let folder = Address::parse("s3://photos//家 %2F/", " backup ", "eu-west-1", "").unwrap();
        let mut options = CreateOptions::new("trip".into());
        options.mode = crate::ArchiveMode::S3Pack;
        assert_eq!(
            folder.destination(&options).unwrap(),
            "s3://photos//家 %2F/trip.gga"
        );
        assert_eq!(folder.profile.as_deref(), Some("backup"));
        assert!(Address::parse("s3://photos/", "", "", "v1").is_err());
        assert!(Address::parse("s3://photos/.gaga/jobs/", "", "", "").is_err());
        assert!(Address::parse("s3://photos/album", "", "", "").is_err());
        let pinned = Address::parse("s3://photos/album.gga", "", "", "v1").unwrap();
        assert_eq!(pinned.version.as_deref(), Some("v1"));
        assert!(pinned.destination(&options).is_err());
        let index = Address::parse("s3://photos/album.ggi", "", "", "").unwrap();
        assert!(index.destination(&options).is_err());
    }

    #[test]
    fn saved_locations_do_not_overwrite_corrupt_or_externally_changed_data() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("locations.json");
        let empty = load(&path).unwrap();
        let mut entries = empty.clone();
        entries.insert(
            "Archive".into(),
            Address::parse("s3://photos/online.gga", "reader", "", "v1").unwrap(),
        );
        persist(&path, &empty, &entries).unwrap();
        assert!(persist(&path, &empty, &empty).is_err());
        assert!(load(&path).unwrap() == entries);
        fs::write(&path, b"{bad").unwrap();
        assert!(load(&path).is_err());
        assert!(persist(&path, &entries, &empty).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{bad");
    }
}
