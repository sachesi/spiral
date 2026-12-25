use std::path::{Path, PathBuf};

use super::*;
use crate::ops::manager::undo_for;

/// A folder of its own under `base`, removed again when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self::under(&std::env::temp_dir(), name)
    }

    fn under(base: &Path, name: &str) -> Self {
        let dir = base.join(format!("spiral-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn file(&self, rel: &str) -> gio::File {
        gio::File::for_path(self.path(rel))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A file at the top, one a folder down and one two folders down.
fn tree(at: &Path) {
    std::fs::create_dir_all(at.join("sub/deep")).unwrap();
    std::fs::write(at.join("a.txt"), "a").unwrap();
    std::fs::write(at.join("sub/b.txt"), "b").unwrap();
    std::fs::write(at.join("sub/deep/c.txt"), "c").unwrap();
}

/// Every file under `at` with what it holds, by its path from `at`.
fn contents(at: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.push((rel, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(at, at, &mut out);
    out.sort();
    out
}

/// Run a job to its end on a main context of its own; the jobs here never ask anything.
fn run_job(kind: JobKind) -> Job {
    let (job, result) = run_job_with(kind, None);
    assert!(result.is_ok(), "the job did not finish");
    job
}

/// Run a job with an optional pre-answered conflict resolution, returning the job and outcome.
fn run_job_with(kind: JobKind, answer: Option<Resolution>) -> (Job, Res<()>) {
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| {
        let mgr = glib::Object::new::<JobManager>();
        let job = Job::new(kind);
        if let Some(resolution) = answer {
            job.imp().apply_all.replace(Some(resolution));
        }
        let result = ctx.block_on(run(&job, &mgr));
        (job, result)
    })
    .unwrap()
}

fn undo(job: &Job) -> Job {
    run_job(undo_for(job).expect("the job can be undone"))
}

#[test]
fn a_copied_folder_holds_everything_and_undo_takes_the_copy_away() {
    let s = Scratch::new("copy");
    tree(&s.path("src/tree"));
    std::fs::create_dir(s.path("dest")).unwrap();
    let job = run_job(JobKind::Transfer {
        pairs: vec![(s.file("src/tree"), s.file("dest"))],
        is_move: false,
    });
    assert_eq!(
        contents(&s.path("dest/tree")),
        contents(&s.path("src/tree"))
    );
    undo(&job);
    assert!(!s.path("dest/tree").exists());
    assert_eq!(contents(&s.path("src/tree")).len(), 3);
}

#[test]
fn a_moved_folder_leaves_nothing_behind_and_undo_brings_it_back() {
    let s = Scratch::new("move");
    tree(&s.path("src/tree"));
    let before = contents(&s.path("src/tree"));
    std::fs::create_dir(s.path("dest")).unwrap();
    let job = run_job(JobKind::Transfer {
        pairs: vec![(s.file("src/tree"), s.file("dest"))],
        is_move: true,
    });
    assert!(!s.path("src/tree").exists());
    assert_eq!(contents(&s.path("dest/tree")), before);
    undo(&job);
    assert!(!s.path("dest/tree").exists());
    assert_eq!(contents(&s.path("src/tree")), before);
}

/// Where the temporary directory and the build directory are on different filesystems,
/// this is the move that copies what the folder holds and removes the folder after.
#[test]
fn a_folder_moved_to_another_place_arrives_whole() {
    let from = Scratch::new("far-from");
    let to = Scratch::under(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("target"),
        "far-to",
    );
    tree(&from.path("tree"));
    let before = contents(&from.path("tree"));
    run_job(JobKind::Transfer {
        pairs: vec![(from.file("tree"), to.file(""))],
        is_move: true,
    });
    assert!(!from.path("tree").exists());
    assert_eq!(contents(&to.path("tree")), before);
}

#[test]
fn a_copy_beside_the_original_is_named_as_one() {
    let s = Scratch::new("beside");
    std::fs::write(s.path("report.txt"), "r").unwrap();
    for _ in 0..2 {
        run_job(JobKind::Transfer {
            pairs: vec![(s.file("report.txt"), s.file(""))],
            is_move: false,
        });
    }
    let names: Vec<String> = contents(&s.0).into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        ["report (copy 2).txt", "report (copy).txt", "report.txt"]
    );
}

#[test]
fn a_deleted_folder_is_gone_with_everything_in_it() {
    let s = Scratch::new("delete");
    tree(&s.path("tree"));
    run_job(JobKind::Delete {
        files: vec![s.file("tree")],
    });
    assert!(!s.path("tree").exists());
}

#[test]
fn a_rename_is_undone_to_the_old_name() {
    let s = Scratch::new("rename");
    std::fs::write(s.path("old.txt"), "o").unwrap();
    let job = run_job(JobKind::Rename {
        renames: vec![(s.file("old.txt"), "new.txt".into())],
    });
    assert!(s.path("new.txt").exists() && !s.path("old.txt").exists());
    undo(&job);
    assert!(s.path("old.txt").exists() && !s.path("new.txt").exists());
}

#[test]
fn renaming_a_file_onto_an_existing_file_can_replace_it() {
    let s = Scratch::new("rename-replace");
    std::fs::write(s.path("old.txt"), "fresh").unwrap();
    std::fs::write(s.path("target.txt"), "stale").unwrap();
    let (job, result) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("old.txt"), "target.txt".into())],
        },
        Some(Resolution::Replace),
    );
    assert!(result.is_ok());
    assert_whole(&job, 1, 0);
    assert_eq!(contents(&s.0), [("target.txt".into(), "fresh".into())]);
    assert_eq!(job.done_message(), "Renamed to “target.txt”");
    assert_eq!(job.landed().len(), 1);
    assert!(job.landed()[0].equal(&s.file("target.txt")));
    undo(&job);
    assert_eq!(contents(&s.0), [("old.txt".into(), "fresh".into())]);
}

#[test]
fn renaming_a_file_with_conflict_can_pick_another_name() {
    let s = Scratch::new("rename-alt");
    std::fs::write(s.path("old.txt"), "fresh").unwrap();
    std::fs::write(s.path("target.txt"), "kept").unwrap();
    let (job, result) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("old.txt"), "target.txt".into())],
        },
        Some(Resolution::Rename("other.txt".into())),
    );
    assert!(result.is_ok());
    assert_whole(&job, 1, 0);
    assert_eq!(
        contents(&s.0),
        [
            ("other.txt".into(), "fresh".into()),
            ("target.txt".into(), "kept".into()),
        ]
    );
    assert_eq!(job.done_message(), "Renamed to “other.txt”");
    undo(&job);
    assert_eq!(
        contents(&s.0),
        [
            ("old.txt".into(), "fresh".into()),
            ("target.txt".into(), "kept".into()),
        ]
    );
}

#[test]
fn renaming_a_file_with_conflict_can_cancel_or_keep_its_name() {
    let s = Scratch::new("rename-cancel");
    std::fs::write(s.path("old.txt"), "fresh").unwrap();
    std::fs::write(s.path("target.txt"), "kept").unwrap();
    let (_, cancelled) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("old.txt"), "target.txt".into())],
        },
        Some(Resolution::Cancel),
    );
    assert!(matches!(cancelled, Err(Fail::Cancelled)));
    assert_eq!(
        contents(&s.0),
        [
            ("old.txt".into(), "fresh".into()),
            ("target.txt".into(), "kept".into()),
        ]
    );
    let (job, unchanged) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("old.txt"), "target.txt".into())],
        },
        Some(Resolution::Rename("old.txt".into())),
    );
    assert!(unchanged.is_ok());
    assert!(undo_for(&job).is_none());
    assert_eq!(
        contents(&s.0),
        [
            ("old.txt".into(), "fresh".into()),
            ("target.txt".into(), "kept".into()),
        ]
    );
}

#[test]
fn renaming_a_file_over_a_symlink_replaces_the_link_without_following_it() {
    let s = Scratch::new("rename-symlink");
    std::fs::write(s.path("pointed.txt"), "untouched").unwrap();
    std::fs::write(s.path("src.txt"), "replacement").unwrap();
    std::os::unix::fs::symlink(s.path("pointed.txt"), s.path("link.txt")).unwrap();
    let (_, result) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("src.txt"), "link.txt".into())],
        },
        Some(Resolution::Replace),
    );
    assert!(result.is_ok());
    assert!(!s.path("link.txt").symlink_metadata().unwrap().is_symlink());
    assert_eq!(
        std::fs::read_to_string(s.path("link.txt")).unwrap(),
        "replacement"
    );
    assert_eq!(
        std::fs::read_to_string(s.path("pointed.txt")).unwrap(),
        "untouched"
    );
}

#[test]
fn renaming_a_folder_onto_an_existing_folder_can_merge_it() {
    let s = Scratch::new("rename-merge");
    tree(&s.path("from"));
    std::fs::create_dir_all(s.path("into/sub")).unwrap();
    std::fs::write(s.path("into/kept.txt"), "k").unwrap();
    std::fs::write(s.path("into/sub/b.txt"), "old-b").unwrap();
    let (job, result) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("from"), "into".into())],
        },
        Some(Resolution::Replace),
    );
    assert!(result.is_ok());
    assert_whole(&job, 6, 0);
    assert!(!s.path("from").exists());
    assert_eq!(
        contents(&s.path("into")),
        [
            ("a.txt".into(), "a".into()),
            ("kept.txt".into(), "k".into()),
            ("sub/b.txt".into(), "b".into()),
            ("sub/deep/c.txt".into(), "c".into()),
        ]
    );
    assert_eq!(job.landed().len(), 1);
    assert!(job.landed()[0].equal(&s.file("into")));
    assert!(undo_for(&job).is_none());
}

#[test]
fn renaming_across_file_and_folder_types_is_refused() {
    let s = Scratch::new("rename-mismatch");
    std::fs::write(s.path("file.txt"), "f").unwrap();
    std::fs::create_dir(s.path("dir")).unwrap();
    std::fs::write(s.path("dir/inside.txt"), "i").unwrap();

    let (_, file_onto_dir) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("file.txt"), "dir".into())],
        },
        Some(Resolution::Replace),
    );
    assert!(matches!(file_onto_dir, Err(Fail::Failed(_))));

    let (_, dir_onto_file) = run_job_with(
        JobKind::Rename {
            renames: vec![(s.file("dir"), "file.txt".into())],
        },
        Some(Resolution::Replace),
    );
    assert!(matches!(dir_onto_file, Err(Fail::Failed(_))));

    assert_eq!(
        contents(&s.0),
        [
            ("dir/inside.txt".into(), "i".into()),
            ("file.txt".into(), "f".into()),
        ]
    );
}

#[test]
fn a_batch_can_swap_two_names_and_undo_the_swap() {
    let s = Scratch::new("swap");
    std::fs::write(s.path("a.txt"), "a").unwrap();
    std::fs::write(s.path("b.txt"), "b").unwrap();
    let job = run_job(JobKind::Rename {
        renames: vec![
            (s.file("a.txt"), "b.txt".into()),
            (s.file("b.txt"), "a.txt".into()),
        ],
    });
    assert_eq!(
        contents(&s.0),
        [("a.txt".into(), "b".into()), ("b.txt".into(), "a".into())]
    );
    undo(&job);
    assert_eq!(
        contents(&s.0),
        [("a.txt".into(), "a".into()), ("b.txt".into(), "b".into())]
    );
}

#[test]
fn a_batch_can_shift_a_run_of_numbers_along() {
    let s = Scratch::new("shift");
    for n in 1..=3 {
        std::fs::write(s.path(&format!("Trip {n}.jpg")), n.to_string()).unwrap();
    }
    run_job(JobKind::Rename {
        renames: (1..=3)
            .map(|n| {
                (
                    s.file(&format!("Trip {n}.jpg")),
                    format!("Trip {}.jpg", n + 1),
                )
            })
            .collect(),
    });
    assert_eq!(
        contents(&s.0),
        [
            ("Trip 2.jpg".into(), "1".into()),
            ("Trip 3.jpg".into(), "2".into()),
            ("Trip 4.jpg".into(), "3".into())
        ]
    );
}

#[test]
fn a_batch_leaves_a_name_it_does_not_change_without_asking() {
    let s = Scratch::new("unchanged");
    std::fs::write(s.path("IMG_1.jpg"), "1").unwrap();
    std::fs::write(s.path("photo.jpg"), "p").unwrap();
    let job = run_job(JobKind::Rename {
        renames: vec![
            (s.file("IMG_1.jpg"), "Trip_1.jpg".into()),
            (s.file("photo.jpg"), "photo.jpg".into()),
        ],
    });
    assert_eq!(
        contents(&s.0),
        [
            ("Trip_1.jpg".into(), "1".into()),
            ("photo.jpg".into(), "p".into())
        ]
    );
    assert_eq!(job.files_done(), 2);
    assert_eq!(job.imp().outcome.borrow().renamed.len(), 1);
}

#[test]
fn a_new_folder_with_a_selection_holds_it_until_undone() {
    let s = Scratch::new("gather");
    std::fs::write(s.path("x.txt"), "x").unwrap();
    std::fs::write(s.path("y.txt"), "y").unwrap();
    let job = run_job(JobKind::NewFolderWith {
        parent: s.file(""),
        name: "Box".into(),
        files: vec![s.file("x.txt"), s.file("y.txt")],
    });
    assert_eq!(
        contents(&s.0),
        [
            ("Box/x.txt".into(), "x".into()),
            ("Box/y.txt".into(), "y".into())
        ]
    );
    undo(&job);
    assert!(!s.path("Box").exists());
    assert_eq!(
        contents(&s.0),
        [("x.txt".into(), "x".into()), ("y.txt".into(), "y".into())]
    );
}

/// A tree of 8 MB, which a bar by bytes has something to show for.
fn heavy(at: &Path) {
    std::fs::create_dir_all(at.join("sub")).unwrap();
    std::fs::write(at.join("a.bin"), vec![1u8; 3_000_000]).unwrap();
    std::fs::write(at.join("sub/b.bin"), vec![2u8; 5_000_000]).unwrap();
}

/// The job got through all the counting pass found, by items and by bytes.
fn assert_whole(job: &Job, files: u64, bytes: u64) {
    assert_eq!((job.files_done(), job.files_total()), (files, files));
    assert_eq!((job.bytes_done(), job.bytes_total()), (bytes, bytes));
}

/// A copy reads every byte, so it is counted first and shown by bytes. A move within
/// one filesystem renames, which is nothing to read and nothing to count: it goes by
/// the items it was given, and the tree under them is never walked.
#[test]
fn a_copy_goes_by_bytes_and_a_move_by_rename_by_the_items_it_was_given() {
    let s = Scratch::new("bytes");
    heavy(&s.path("src/tree"));
    std::fs::create_dir(s.path("dest")).unwrap();
    let copy = run_job(JobKind::Transfer {
        pairs: vec![(s.file("src/tree"), s.file("dest"))],
        is_move: false,
    });
    assert_whole(&copy, 4, 8_000_000);
    std::fs::create_dir(s.path("away")).unwrap();
    let rename = run_job(JobKind::Transfer {
        pairs: vec![(s.file("dest/tree"), s.file("away"))],
        is_move: true,
    });
    assert_whole(&rename, 1, 0);
    assert!(s.path("away/tree/sub/b.bin").exists());
}

/// A folder moved onto one of the same name is merged item by item; what it holds is
/// counted when it is met, so the bar still ends where it says it will.
#[test]
fn a_merge_counts_what_it_finds_on_the_way() {
    let s = Scratch::new("merge");
    heavy(&s.path("src/tree"));
    std::fs::create_dir_all(s.path("dest/tree")).unwrap();
    std::fs::write(s.path("dest/tree/kept.txt"), "k").unwrap();
    let (job, result) = run_job_with(
        JobKind::Transfer {
            pairs: vec![(s.file("src/tree"), s.file("dest"))],
            is_move: true,
        },
        Some(Resolution::Replace),
    );
    assert!(result.is_ok());
    assert_whole(&job, 4, 0);
    assert!(s.path("dest/tree/kept.txt").exists());
    assert!(s.path("dest/tree/sub/b.bin").exists());
    assert!(!s.path("src/tree").exists());
}

#[test]
fn a_move_to_another_place_is_done_by_bytes_and_says_so_on_the_way() {
    let from = Scratch::new("bytes-far-from");
    let to = Scratch::under(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("target"),
        "bytes-far-to",
    );
    heavy(&from.path("tree"));
    std::fs::write(from.path("big.bin"), vec![3u8; 64_000_000]).unwrap();
    let ctx = glib::MainContext::new();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let job = ctx
        .with_thread_default(|| {
            let mgr = glib::Object::new::<JobManager>();
            let job = Job::new(JobKind::Transfer {
                pairs: vec![
                    (from.file("tree"), to.file("")),
                    (from.file("big.bin"), to.file("")),
                ],
                is_move: true,
            });
            let seen = seen.clone();
            job.connect_bytes_done_notify(move |job| seen.borrow_mut().push(job.bytes_done()));
            assert!(ctx.block_on(run(&job, &mgr)).is_ok());
            job
        })
        .unwrap();
    assert_whole(&job, 5, 72_000_000);
    let seen = seen.borrow();
    assert!(seen.is_sorted(), "the bytes done went back: {seen:?}");
    assert!(
        seen.iter()
            .any(|b| (8_000_000..72_000_000).contains(b) && *b != 8_000_000),
        "nothing was said of the big file on its way: {seen:?}"
    );
}

/// Both are as quick over a large file as over a small one, so both count items and
/// neither claims a size it would only show standing still at.
#[test]
fn a_delete_and_permissions_are_done_by_items() {
    let s = Scratch::new("items");
    heavy(&s.path("tree"));
    let modes = run_job(JobKind::SetPermissions {
        folder: s.file("tree"),
        files: (0o600, 0o777),
        folders: (0o700, 0o777),
    });
    assert_whole(&modes, 4, 0);
    let delete = run_job(JobKind::Delete {
        files: vec![s.file("tree")],
    });
    assert_whole(&delete, 4, 0);
    assert!(!s.path("tree").exists());
}

#[test]
fn a_new_document_is_empty_or_a_copy_of_its_template_until_undone() {
    use std::os::unix::fs::PermissionsExt;
    let s = Scratch::new("document");
    std::fs::write(s.path("template.odt"), "body").unwrap();
    std::fs::set_permissions(
        s.path("template.odt"),
        std::fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    let empty = run_job(JobKind::CreateFile {
        parent: s.file(""),
        name: "Notes.txt".into(),
        template: None,
    });
    let copy = run_job(JobKind::CreateFile {
        parent: s.file(""),
        name: "Letter.odt".into(),
        template: Some(s.file("template.odt")),
    });
    assert_eq!(std::fs::read_to_string(s.path("Notes.txt")).unwrap(), "");
    assert_eq!(
        std::fs::read_to_string(s.path("Letter.odt")).unwrap(),
        "body"
    );
    // A document of its own, to be written to: the template's being read-only is not.
    let mode = std::fs::metadata(s.path("Letter.odt"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o200, 0, "the copy is read-only: {mode:o}");
    undo(&empty);
    undo(&copy);
    assert!(!s.path("Notes.txt").exists() && !s.path("Letter.odt").exists());
    assert!(s.path("template.odt").exists());
}

#[test]
fn links_point_at_their_files_and_undo_takes_only_the_links() {
    let s = Scratch::new("link");
    std::fs::write(s.path("a.txt"), "a").unwrap();
    std::fs::create_dir(s.path("dest")).unwrap();
    let job = run_job(JobKind::Link {
        files: vec![s.file("a.txt")],
        dest: s.file("dest"),
    });
    let link = std::fs::read_dir(s.path("dest"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(std::fs::read_link(&link).unwrap(), s.path("a.txt"));
    undo(&job);
    assert!(!link.exists() && link.symlink_metadata().is_err());
    assert!(s.path("a.txt").exists());
}

#[test]
fn a_new_folder_undone_can_be_made_again() {
    let s = Scratch::new("refold");
    std::fs::write(s.path("x.txt"), "x").unwrap();
    let job = run_job(JobKind::NewFolderWith {
        parent: s.file(""),
        name: "Box".into(),
        files: vec![s.file("x.txt")],
    });
    let unfolded = undo(&job);
    assert!(!s.path("Box").exists() && s.path("x.txt").exists());
    undo(&unfolded);
    assert_eq!(contents(&s.0), [("Box/x.txt".into(), "x".into())]);
}

#[test]
fn a_folder_given_something_else_since_is_kept_when_undone() {
    let s = Scratch::new("unfold-kept");
    std::fs::write(s.path("x.txt"), "x").unwrap();
    let job = run_job(JobKind::NewFolderWith {
        parent: s.file(""),
        name: "Box".into(),
        files: vec![s.file("x.txt")],
    });
    std::fs::write(s.path("Box/later.txt"), "l").unwrap();
    undo(&job);
    assert_eq!(
        contents(&s.0),
        [
            ("Box/later.txt".into(), "l".into()),
            ("x.txt".into(), "x".into())
        ]
    );
}

#[test]
fn a_delete_cannot_be_undone() {
    let s = Scratch::new("no-undo");
    std::fs::write(s.path("a.txt"), "a").unwrap();
    let job = run_job(JobKind::Delete {
        files: vec![s.file("a.txt")],
    });
    assert!(undo_for(&job).is_none());
}
