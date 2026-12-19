//! Opt-in macOS tests mount a private, fixed-size image under the test
//! workspace. Never run an unbounded fill loop or accept a user mount path.
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};
use tempfile::TempDir;

const MIB: u64 = 1 << 20;

pub struct Volume {
    root: TempDir,
    mount: PathBuf,
}

impl Volume {
    pub fn new() -> Self {
        let mut root = tempfile::tempdir().unwrap();
        let image = root.path().join("limited.dmg");
        let mount = root.path().join("volume");
        fs::create_dir(&mount).unwrap();
        let create = Command::new("/usr/bin/hdiutil")
            .args([
                "create", "-size", "32m", "-fs", "HFS+", "-volname", "GagaTest",
            ])
            .arg(&image)
            .output()
            .unwrap();
        assert!(create.status.success(), "{create:?}");
        // If attachment or detachment fails, never recursively remove a
        // directory that might still contain a mounted filesystem.
        root.disable_cleanup(true);
        let attach = Command::new("/usr/bin/hdiutil")
            .args(["attach", "-nobrowse", "-noautoopen", "-mountpoint"])
            .arg(&mount)
            .arg(&image)
            .output()
            .unwrap();
        assert!(attach.status.success(), "{attach:?}");
        let volume = Self { root, mount };
        assert_ne!(
            volume.path().metadata().unwrap().dev(),
            volume.root.path().metadata().unwrap().dev()
        );
        volume
    }

    pub fn path(&self) -> &Path {
        &self.mount
    }

    /// Keep enough room for SQLite transactions but less than the next part.
    pub fn reserve_space(&self) -> tempfile::NamedTempFile {
        let stat = rustix::fs::statvfs(self.path()).unwrap();
        let free = stat.f_bavail.checked_mul(stat.f_frsize).unwrap();
        assert!((4 * MIB..=32 * MIB).contains(&free));
        let mut filler = tempfile::NamedTempFile::new_in(self.path()).unwrap();
        let block = vec![42; 256 << 10];
        for _ in 0..(free - MIB) / block.len() as u64 {
            filler.write_all(&block).unwrap();
        }
        filler.as_file().sync_all().unwrap();
        filler
    }
}

fn detach(mut run: impl FnMut() -> io::Result<Output>, delay: Duration) -> io::Result<Output> {
    // Spotlight or fseventsd can hold the volume briefly after a write.
    // Avoid parsing localized hdiutil diagnostics or forcing an unmount.
    let mut output = run()?;
    for _ in 1..8 {
        if output.status.success() {
            break;
        }
        std::thread::sleep(delay);
        output = run()?;
    }
    Ok(output)
}

#[test]
fn detach_retries_busy_volume_and_stops_on_success_or_exhaustion() {
    use std::os::unix::process::ExitStatusExt;
    for (busy, expected) in [(0, 1), (2, 3), (usize::MAX, 8)] {
        let mut attempts = 0;
        let output = detach(
            || {
                attempts += 1;
                let failed = attempts <= busy;
                Ok(Output {
                    status: std::process::ExitStatus::from_raw(i32::from(failed) << 8),
                    stdout: vec![],
                    stderr: if failed {
                        b"Resource busy".to_vec()
                    } else {
                        vec![]
                    },
                })
            },
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(attempts, expected);
        assert_eq!(output.status.success(), attempts > busy);
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let result = detach(
            || {
                Command::new("/usr/bin/hdiutil")
                    .arg("detach")
                    .arg(&self.mount)
                    .output()
            },
            Duration::from_millis(150),
        );
        if result.as_ref().is_ok_and(|o| o.status.success()) {
            self.root.disable_cleanup(false);
        } else {
            eprintln!("Failed to detach {:?} with {result:?}", self.mount);
            if !std::thread::panicking() {
                panic!("test volume still mounted");
            }
        }
    }
}

pub fn assert_disk_full(err: &gaga_app::Error) {
    assert_eq!(err.kind(), gaga_app::ErrorKind::ResourceLimit, "{err:?}");
    let cause = std::error::Error::source(err)
        .unwrap()
        .downcast_ref::<io::Error>()
        .unwrap();
    assert_eq!(
        cause.raw_os_error(),
        Some(rustix::io::Errno::NOSPC.raw_os_error())
    );
}
