use std::fs;
use tempfile::TempDir;

pub fn workspace() -> TempDir {
    tempfile::tempdir().unwrap()
}

pub fn photos() -> TempDir {
    let job = workspace();
    let photos = job.path().join("photos");
    fs::create_dir_all(photos.join("2024/empty")).unwrap();
    fs::write(photos.join("2024/birthday.jpg"), vec![42; 150_000]).unwrap();
    fs::write(photos.join("2024-"), b"abc").unwrap();
    fs::write(photos.join("🐣"), b"").unwrap();
    job
}
