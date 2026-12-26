use std::path::PathBuf;

use crate::gio;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("spiral-archive-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn archive_mimes() {
    assert!(super::is_archive("application/zip"));
    assert!(super::is_archive("application/x-compressed-tar"));
    assert!(!super::is_archive("text/plain"));
    assert!(!super::is_archive("inode/directory"));
    for t in [
        "application/zip",
        "application/x-7z-compressed",
        "application/vnd.rar",
        "application/x-tar",
        "application/x-compressed-tar",
        "application/gzip",
        "application/x-iso9660-image",
        "application/vnd.debian.binary-package",
        "application/x-rpm",
        "application/vnd.ms-cab-compressed",
        "application/x-cpio",
        "application/x-lha",
        "application/x-arj",
        "application/x-xar",
        "application/x-lzma",
        "application/zstd",
        "application/x-lz4-compressed-tar",
    ] {
        assert!(!gio::content_type_is_a("inode/directory", t), "{t}");
    }
    assert_eq!(super::stem("a.tar.gz"), "a");
    assert_eq!(super::stem("b.zip"), "b");
}

#[test]
fn what_tar_says_and_is_told() {
    assert_eq!(super::checkpoint("/usr/bin/tar: #300"), Some(300));
    assert_eq!(super::checkpoint("tar: a #1: Cannot open"), None);
    assert_eq!(super::in_tar(0), 512);
    assert_eq!(super::in_tar(513), 512 + 1024);
    assert_eq!(
        super::tar_filter("application/x-xz-compressed-tar"),
        Some(&["-J"][..])
    );
    assert_eq!(super::tar_filter("application/x-tar"), Some(&[][..]));
    assert_eq!(super::tar_filter("application/zip"), None);
}

#[test]
fn unique_name_does_not_overwrite_a_dangling_symlink() {
    let s = Scratch::new("dangling");
    std::os::unix::fs::symlink(s.0.join("missing"), s.0.join("report.txt")).unwrap();
    assert_eq!(super::unique_name(&s.0, "report", ".txt"), "report (2).txt");
}

#[test]
fn work_dirs_in_the_same_folder_never_collide() {
    let s = Scratch::new("workdir");
    let first = super::work_dir(&s.0, super::COMPRESS_WORK);
    let second = super::work_dir(&s.0, super::COMPRESS_WORK);
    assert_ne!(first, second);
    assert!(
        first
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(super::COMPRESS_WORK)
    );
    assert!(
        second
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(super::COMPRESS_WORK)
    );
}

#[test]
fn place_keeps_existing_dangling_symlink_and_preserves_extracted_symlink_extension() {
    let s = Scratch::new("place-link");
    let work = s.0.join("work");
    std::fs::create_dir(&work).unwrap();
    std::os::unix::fs::symlink(s.0.join("missing"), s.0.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(s.0.join("missing-inner"), work.join("link.txt")).unwrap();

    let placed = super::place(&work, &s.0, "bundle.zip").unwrap();
    assert_eq!(placed.file_name().unwrap(), "link (2).txt");
    assert!(
        s.0.join("link.txt")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert!(placed.symlink_metadata().unwrap().is_symlink());
}
