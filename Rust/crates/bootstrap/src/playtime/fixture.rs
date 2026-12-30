//! Small, exclusively owned test directory next to the test binary.
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
pub(crate) struct Fixture(pub PathBuf);

impl Fixture {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        let path = parent.join(format!(
            "bootstrap-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

fn clean_owned(root: &Path, path: &Path) {
    use std::os::windows::fs::MetadataExt;
    assert!(path.is_absolute() && path.starts_with(root));
    let metadata = fs::symlink_metadata(path).unwrap();
    assert_eq!(
        metadata.file_attributes() & 0x400,
        0,
        "unexpected reparse point"
    );
    if metadata.is_file() {
        fs::remove_file(path).unwrap();
    } else {
        for file in fs::read_dir(path).unwrap() {
            clean_owned(root, &file.unwrap().path());
        }
        fs::remove_dir(path).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let parent = env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        assert_eq!(self.0.parent(), Some(parent.as_path()));
        assert!(
            self.0
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("bootstrap-")
        );
        clean_owned(&self.0, &self.0);
    }
}
