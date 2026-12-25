//! The actual I/O of a job: counting, recursive transfer/delete, trash, rename, create, restore.

use futures_util::StreamExt;
use gettextrs::{gettext, ngettext};

use crate::adw::prelude::*;
use crate::gtk::subclass::prelude::ObjectSubclassIsExt;
use crate::ops::conflict::{ErrorChoice, ask_conflict, ask_error};
use crate::ops::job::{Job, JobKind, Resolution, name};
use crate::ops::manager::JobManager;
use crate::{adw, gio, glib};

const PRIO: glib::Priority = glib::Priority::DEFAULT;
const NOFOLLOW: gio::FileQueryInfoFlags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;

pub enum Fail {
    Cancelled,
    Failed(String),
}

type Res<T> = Result<T, Fail>;

pub async fn run(job: &Job, mgr: &JobManager) -> Res<()> {
    match job.kind() {
        JobKind::Transfer { pairs, is_move } => {
            // A move within one filesystem is a rename of each item, however much it
            // holds, so nothing is counted first: walking a large tree would take longer
            // than the move itself, and a rename is done whole or not at all.
            if is_move && renames_only(&pairs).await {
                job.set_files_total(pairs.len() as u64);
                job.start_clock();
            } else {
                count(job, pairs.iter().map(|(s, _)| s.clone()).collect()).await;
            }
            let mut warned_recursive = false;
            for (src, dest_dir) in pairs {
                let same_parent = src.parent().is_some_and(|p| p.equal(&dest_dir));
                if same_parent && is_move {
                    continue;
                }
                if dest_dir.equal(&src) || dest_dir.has_prefix(&src) {
                    if !warned_recursive {
                        warned_recursive = true;
                        let dialog = adw::AlertDialog::builder()
                            .heading(if is_move {
                                gettext("You cannot move a folder into itself.")
                            } else {
                                gettext("You cannot copy a folder into itself.")
                            })
                            .body(gettext(
                                "The destination folder is inside the source folder.",
                            ))
                            .build();
                        dialog.add_response("ok", &gettext("_OK"));
                        let window = mgr.parent_window(job);
                        let waiting = job.waiting();
                        dialog.choose_future(Some(&window)).await;
                        drop(waiting);
                    }
                    continue;
                }
                let dest_name = if same_parent {
                    unique_copy_name(&dest_dir, &name(&src)).await
                } else {
                    name(&src)
                };
                let dest = transfer_one(job, mgr, &src, &dest_dir, &dest_name, is_move).await?;
                if let Some(dest) = dest {
                    let mut out = job.imp().outcome.borrow_mut();
                    if is_move {
                        out.moved.push((src.clone(), dest));
                    } else {
                        out.created.push(dest);
                    }
                }
            }
        }
        JobKind::Trash { files } => {
            let total = files.len();
            job.set_files_total(total as u64);
            // Asked once: from then on what the trash cannot take is deleted without asking
            // again, while everything else still goes to the trash. Those come at the end,
            // counted and shown as the delete they are rather than as trashed items.
            let mut to_delete: Vec<gio::File> = Vec::new();
            let mut delete_allowed = false;
            for (i, f) in files.into_iter().enumerate() {
                let more = i + 1 < total;
                loop {
                    match f.trash_future(PRIO).await {
                        Ok(()) => {
                            crate::tags::trashed(&f);
                            crate::starred::trashed(&f);
                            job.imp().outcome.borrow_mut().trashed.push(f.clone());
                            break;
                        }
                        Err(e) if e.matches(gio::IOErrorEnum::NotSupported) => {
                            if !delete_allowed
                                && !confirm_permanent_delete(job, mgr, &f, more).await
                            {
                                return Err(Fail::Cancelled);
                            }
                            delete_allowed = true;
                            to_delete.push(f.clone());
                            break;
                        }
                        Err(e) => {
                            // Translators: fills %v in “Error While %v “%s””.
                            match ask_about(job, mgr, &gettext("Trashing"), &f, &e).await {
                                ErrorChoice::Skip => break,
                                ErrorChoice::Retry => continue,
                                ErrorChoice::Cancel => return Err(Fail::Cancelled),
                            }
                        }
                    }
                }
                job.set_files_done(job.files_done() + 1);
                job.report(true);
            }
            if !to_delete.is_empty() {
                let gone = delete_all(job, mgr, to_delete).await?;
                job.imp().outcome.borrow_mut().deleted.extend(gone);
            }
        }
        JobKind::Delete { files } => {
            delete_all(job, mgr, files).await?;
        }
        JobKind::Rename { renames } => rename_all(job, mgr, renames).await?,
        JobKind::CreateFolder { parent, name } => {
            let dir = parent.child(&name);
            dir.make_directory_future(PRIO)
                .await
                .map_err(|e| Fail::Failed(e.message().to_string()))?;
            job.imp().outcome.borrow_mut().created.push(dir);
        }
        JobKind::NewFolderWith {
            parent,
            name: folder_name,
            files,
        } => {
            let dir = parent.child(&folder_name);
            dir.make_directory_future(PRIO)
                .await
                .map_err(|e| Fail::Failed(e.message().to_string()))?;
            job.imp().outcome.borrow_mut().created.push(dir.clone());
            count(job, files.clone()).await;
            for src in files {
                if let Some(dest) = transfer_one(job, mgr, &src, &dir, &name(&src), true).await? {
                    job.imp().outcome.borrow_mut().moved.push((src, dest));
                }
            }
        }
        JobKind::SetPermissions {
            folder,
            files,
            folders,
        } => {
            count(job, vec![folder.clone()]).await;
            // A mode is set on an item whatever it weighs, so this one goes by items.
            job.set_bytes_total(0);
            let mut failed = 0u32;
            set_permissions(job, &folder, files, folders, &mut failed).await?;
            if failed > 0 {
                return Err(Fail::Failed(
                    ngettext(
                        "The permissions of %d item could not be changed.",
                        "The permissions of %d items could not be changed.",
                        failed,
                    )
                    .replace("%d", &failed.to_string()),
                ));
            }
        }
        JobKind::Unfold { folder, pairs } => {
            count(job, pairs.iter().map(|(item, _)| item.clone()).collect()).await;
            for (item, to) in pairs {
                if let Some(dest) = transfer_one(job, mgr, &item, &to, &name(&item), true).await? {
                    job.imp().outcome.borrow_mut().moved.push((item, dest));
                }
            }
            // Only an empty folder can be deleted this way; one given something else since
            // stays, with that in it.
            let _ = folder.delete_future(PRIO).await;
        }
        JobKind::CreateFile {
            parent,
            name,
            template,
        } => {
            let file = parent.child(&name);
            match template {
                Some(template) => {
                    // Templates are documents to start from, so what the copy leaves is a
                    // file of its own: none of the source's times or permissions follow it.
                    let (copy, progress) =
                        template.copy_future(&file, gio::FileCopyFlags::TARGET_DEFAULT_PERMS, PRIO);
                    let (result, ()) = futures_util::join!(copy, progress.for_each(|_| async {}));
                    result.map_err(|e| Fail::Failed(e.message().to_string()))?;
                }
                None => {
                    let stream = file
                        .create_future(gio::FileCreateFlags::NONE, PRIO)
                        .await
                        .map_err(|e| Fail::Failed(e.message().to_string()))?;
                    let _ = stream.close_future(PRIO).await;
                }
            }
            job.imp().outcome.borrow_mut().created.push(file);
        }
        JobKind::SaveImage { parent, image } => {
            let file = parent.child(&unique_image_name(&parent).await);
            let image = image.clone();
            let png = gio::spawn_blocking(move || image.save_to_png_bytes())
                .await
                .map_err(|_| Fail::Failed("interrupted".into()))?;
            let stream = file
                .create_future(gio::FileCreateFlags::NONE, PRIO)
                .await
                .map_err(|e| Fail::Failed(e.message().to_string()))?;
            let write = stream.write_all_future(png.to_vec(), PRIO).await;
            let _ = stream.close_future(PRIO).await;
            match write {
                Ok((_, _, Some(e))) | Err((_, e)) => {
                    let _ = file.delete_future(PRIO).await;
                    return Err(Fail::Failed(e.message().to_string()));
                }
                Ok(_) => job.imp().outcome.borrow_mut().created.push(file),
            }
        }
        JobKind::Extract { archives, dest } => {
            job.set_files_total(archives.len() as u64);
            super::archive::extract(job, mgr, archives, dest).await?;
        }
        JobKind::Compress {
            files,
            dest,
            file_name,
            password,
        } => {
            super::archive::compress(job, files, dest, file_name, password).await?;
        }
        JobKind::Link { files, dest } => {
            job.set_files_total(files.len() as u64);
            for f in files {
                let Some(target) = f.path() else {
                    return Err(Fail::Failed(gettext("Links can only point at local files")));
                };
                let link = dest.child(&unique_link_name(&dest, &f).await);
                let target = target.to_string_lossy().into_owned();
                match link.make_symbolic_link_future(&target, PRIO).await {
                    Ok(()) => job.imp().outcome.borrow_mut().created.push(link),
                    Err(e) => return Err(Fail::Failed(e.message().to_string())),
                }
                job.set_files_done(job.files_done() + 1);
                job.report(true);
            }
        }
        JobKind::Restore { pairs } => {
            job.set_files_total(pairs.len() as u64);
            for (item, original) in pairs {
                if let Some(parent) = original.parent()
                    && !exists(&parent).await
                {
                    let _ = gio::spawn_blocking(move || {
                        parent.make_directory_with_parents(gio::Cancellable::NONE)
                    })
                    .await;
                }
                let Some(parent) = original.parent() else {
                    continue;
                };
                // Where it lands: the original place, or beside it under another name when
                // something has taken that one since.
                if let Some(dest) =
                    transfer_one(job, mgr, &item, &parent, &name(&original), true).await?
                {
                    // The index let it go with the trashing. What it carried then comes
                    // back, and its own tags are read from it as well, for an item trashed
                    // before Spiral last started.
                    crate::tags::restored(&original, &dest);
                    crate::starred::restored(&original, &dest);
                    if let Ok(info) = dest
                        .query_info_future(
                            crate::tags::ATTRIBUTE,
                            gio::FileQueryInfoFlags::NONE,
                            PRIO,
                        )
                        .await
                    {
                        crate::tags::note(&dest, &crate::tags::of_info(&info));
                    }
                    job.imp()
                        .outcome
                        .borrow_mut()
                        .moved
                        .push((item.clone(), dest));
                }
            }
        }
    }
    job.report(true);
    Ok(())
}

/// What to do about an error, with the job's clock stopped while the question is up.
async fn ask_about(
    job: &Job,
    mgr: &JobManager,
    verb: &str,
    file: &gio::File,
    error: &glib::Error,
) -> ErrorChoice {
    let window = mgr.parent_window(job);
    let _waiting = job.waiting();
    ask_error(&window, verb, file, error).await
}

fn relocate_metadata(from: &gio::File, to: &gio::File) {
    crate::tags::relocate(from, to);
    crate::starred::relocate(from, to);
    crate::bookmarks::relocate(from, to);
    crate::prefs::relocate_hidden_places(from, to);
    crate::folder_model::moved(from, to);
}

/// Rename one item. When `new_name` is already taken by another item of the same kind,
/// ask whether to replace (or merge, for a folder) or pick another name.
async fn rename_one(job: &Job, mgr: &JobManager, file: gio::File, mut new_name: String) -> Res<()> {
    job.set_files_total(1);
    let old = name(&file);
    loop {
        if new_name == old {
            job.set_files_done(1);
            job.report(true);
            return Ok(());
        }
        match file.set_display_name_future(&new_name, PRIO).await {
            Ok(new_file) => {
                relocate_metadata(&file, &new_file);
                job.imp().outcome.borrow_mut().renamed.push((new_file, old));
                job.set_files_done(1);
                job.report(true);
                return Ok(());
            }
            Err(e) if e.matches(gio::IOErrorEnum::Exists) => {
                let Some(parent) = file.parent() else {
                    return Err(Fail::Failed(e.message().to_string()));
                };
                let dest = parent.child(&new_name);
                let Ok(dest_info) = dest
                    .query_info_future("standard::type", NOFOLLOW, PRIO)
                    .await
                else {
                    return Err(Fail::Failed(e.message().to_string()));
                };
                let src_is_dir = file_type(&file).await == gio::FileType::Directory;
                let dest_is_dir = dest_info.file_type() == gio::FileType::Directory;
                if src_is_dir != dest_is_dir {
                    return Err(Fail::Failed(e.message().to_string()));
                }
                match resolve_conflict(job, mgr, &file, &dest, src_is_dir, false).await? {
                    Step::Skip => return Ok(()),
                    Step::Rename(chosen) => new_name = chosen,
                    Step::Overwrite if src_is_dir => {
                        return merge_renamed_folder(job, mgr, &file, &dest).await;
                    }
                    Step::Overwrite => {
                        replace_renamed_file(job, &file, &dest, old).await?;
                        return Ok(());
                    }
                }
            }
            Err(e) => return Err(Fail::Failed(e.message().to_string())),
        }
    }
}

async fn replace_renamed_file(
    job: &Job,
    file: &gio::File,
    dest: &gio::File,
    old: String,
) -> Res<()> {
    let flags = gio::FileCopyFlags::OVERWRITE
        | gio::FileCopyFlags::NOFOLLOW_SYMLINKS
        | gio::FileCopyFlags::ALL_METADATA;
    let (fut, progress) = file.move_future(dest, flags, PRIO);
    let (result, ()) = futures_util::join!(fut, progress.for_each(|_| async {}));
    result.map_err(|e| Fail::Failed(e.message().to_string()))?;
    crate::tags::forget_all(dest);
    crate::starred::forget_all(dest);
    relocate_metadata(file, dest);
    job.imp()
        .outcome
        .borrow_mut()
        .renamed
        .push((dest.clone(), old));
    job.set_files_done(1);
    job.report(true);
    Ok(())
}

async fn merge_renamed_folder(
    job: &Job,
    mgr: &JobManager,
    file: &gio::File,
    dest: &gio::File,
) -> Res<()> {
    let (mut items, mut bytes) = (0, 0);
    count_one(job, file, &mut items, &mut bytes).await;
    job.set_files_total(items);
    job.start_clock();
    job.set_files_done(1);
    job.report(true);
    let mut all_moved = true;
    for (child, cinfo) in children(file, "standard::name").await {
        let moved = transfer_one(
            job,
            mgr,
            &child,
            dest,
            &cinfo.name().to_string_lossy(),
            true,
        )
        .await?;
        all_moved &= moved.is_some();
    }
    // Translators: fills %v in “Error While %v “%s””.
    if all_moved && delete_or_ask(job, mgr, &gettext("Renaming"), file).await? {
        relocate_metadata(file, dest);
        job.imp()
            .outcome
            .borrow_mut()
            .moved
            .push((file.clone(), dest.clone()));
    }
    job.report(true);
    Ok(())
}

/// Give each file of `renames` its new name. A file whose name another of them takes steps
/// aside first, under a name of its own, so names can be swapped and a run of numbers
/// shifted along; one left there by a skip or a cancel gets its old name back.
async fn rename_all(job: &Job, mgr: &JobManager, renames: Vec<(gio::File, String)>) -> Res<()> {
    if renames.len() == 1 {
        let (file, new_name) = renames.into_iter().next().expect("checked len == 1");
        return rename_one(job, mgr, file, new_name).await;
    }
    job.set_files_total(renames.len() as u64);
    let mut aside = Aside::default();
    let mut current = Vec::with_capacity(renames.len());
    for (at, (file, _)) in renames.iter().enumerate() {
        let taken = renames
            .iter()
            .enumerate()
            .any(|(other, (sibling, new_name))| {
                other != at
                    && sibling
                        .parent()
                        .is_some_and(|p| p.child(new_name).equal(file))
            });
        let stepped = if taken {
            let temporary = format!(".spiral-renaming-{}-{at}", std::process::id());
            file.set_display_name_future(&temporary, PRIO).await.ok()
        } else {
            None
        };
        if let Some(temporary) = &stepped {
            aside.0.push((temporary.clone(), name(file)));
        }
        current.push(stepped.unwrap_or_else(|| file.clone()));
    }
    for ((file, new_name), now) in renames.into_iter().zip(current) {
        let old = name(&file);
        // GIO refuses a name the file already has; a rule that leaves it alone is done.
        while old != new_name || !now.equal(&file) {
            match now.set_display_name_future(&new_name, PRIO).await {
                Ok(new_file) => {
                    aside.0.retain(|(temporary, _)| !temporary.equal(&now));
                    relocate_metadata(&file, &new_file);
                    job.imp().outcome.borrow_mut().renamed.push((new_file, old));
                    break;
                }
                Err(e) => {
                    // Translators: fills %v in “Error While %v “%s””.
                    match ask_about(job, mgr, &gettext("Renaming"), &file, &e).await {
                        ErrorChoice::Skip => break,
                        ErrorChoice::Retry => continue,
                        ErrorChoice::Cancel => return Err(Fail::Cancelled),
                    }
                }
            }
        }
        job.set_files_done(job.files_done() + 1);
        job.report(true);
    }
    aside.put_back().await;
    Ok(())
}

/// Files a batch rename moved out of the way, each under its temporary name with the name
/// it had. Whatever is still here when the job is dropped, cancelled or stopped by an
/// error is put back on the main loop.
#[derive(Default)]
struct Aside(Vec<(gio::File, String)>);

impl Aside {
    async fn put_back(&mut self) {
        for (temporary, old) in std::mem::take(&mut self.0) {
            if let Err(e) = temporary.set_display_name_future(&old, PRIO).await {
                glib::g_debug!(
                    "spiral",
                    "cannot rename {} back to {old}: {e}",
                    temporary.uri()
                );
            }
        }
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let mut left = Self(std::mem::take(&mut self.0));
            glib::spawn_future_local(async move { left.put_back().await });
        }
    }
}

/// `more`: other items come after this one, and the answer covers those the trash cannot
/// take either.
async fn confirm_permanent_delete(
    job: &Job,
    mgr: &JobManager,
    file: &gio::File,
    more: bool,
) -> bool {
    let body = if more {
        gettext(
            "This location does not support trashing. Delete it permanently instead, along with any other item that cannot be trashed either?",
        )
    } else {
        gettext("This location does not support trashing. Delete it permanently instead?")
    };
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("Cannot Move “%s” to Trash").replace("%s", &name(file)))
        .body(body)
        .close_response("cancel")
        .build();
    dialog.add_responses(&[
        ("cancel", &gettext("_Cancel")),
        ("delete", &gettext("_Delete Permanently")),
    ]);
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    let window = mgr.parent_window(job);
    let _waiting = job.waiting();
    dialog.choose_future(Some(&window)).await == "delete"
}

/// Whether every pair would move by a rename: each source on the same filesystem as the
/// folder it goes to. Where that cannot be told, it is taken for a transfer that has to be
/// counted.
async fn renames_only(pairs: &[(gio::File, gio::File)]) -> bool {
    let mut dests: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    for (src, dest_dir) in pairs {
        let key = dest_dir.uri().to_string();
        if !dests.contains_key(&key) {
            let id = filesystem_of(dest_dir).await;
            dests.insert(key.clone(), id);
        }
        let dest = &dests[&key];
        if dest.is_none() || &filesystem_of(src).await != dest {
            return false;
        }
    }
    true
}

/// The filesystem an item is on as GIO names it; None where it does not say.
async fn filesystem_of(file: &gio::File) -> Option<String> {
    let info = file
        .query_info_future("id::filesystem", NOFOLLOW, PRIO)
        .await
        .ok()?;
    info.attribute_string("id::filesystem")
        .map(|id| id.to_string())
}

/// First counting pass: total files and bytes, so progress is meaningful. Errors are ignored.
async fn count(job: &Job, files: Vec<gio::File>) {
    let mut n = 0u64;
    let mut bytes = 0u64;
    for f in files {
        count_one(job, &f, &mut n, &mut bytes).await;
    }
    job.set_files_total(n);
    job.set_bytes_total(bytes);
    job.imp().counted.set(true);
    job.start_clock();
    job.report(true);
}

async fn count_one(job: &Job, file: &gio::File, n: &mut u64, bytes: &mut u64) {
    let Ok(info) = file
        .query_info_future("standard::type,standard::size", NOFOLLOW, PRIO)
        .await
    else {
        return;
    };
    if info.file_type() == gio::FileType::Directory && !in_trash(file) {
        let before = (*n, *bytes);
        *n += 1;
        for (child, cinfo) in children(file, "standard::type,standard::size,standard::name").await {
            if cinfo.file_type() == gio::FileType::Directory {
                Box::pin(count_one(job, &child, n, bytes)).await;
            } else {
                *n += 1;
                *bytes += crate::file_utils::size_of(&cinfo);
            }
            job.report_counting(*n);
        }
        job.imp()
            .weights
            .borrow_mut()
            .insert(file.uri().into(), (*n - before.0, *bytes - before.1));
    } else {
        *n += 1;
        *bytes += crate::file_utils::size_of(&info);
    }
}

/// Set the permissions of `dir`, then of what it holds, folders and files each by their
/// `(value, mask)`. Links are left alone: changing a link's mode changes its target, which
/// may be anywhere. What cannot be changed is counted in `failed` and passed over, since
/// the same refusal tends to come for every file of a tree someone else owns.
async fn set_permissions(
    job: &Job,
    dir: &gio::File,
    files: (u32, u32),
    folders: (u32, u32),
    failed: &mut u32,
) -> Res<()> {
    let set = |file: gio::File, mode: u32, (value, mask): (u32, u32)| async move {
        let info = gio::FileInfo::new();
        info.set_attribute_uint32("unix::mode", (mode & !mask) | value);
        file.set_attributes_future(&info, NOFOLLOW, PRIO).await
    };
    let mode = match dir.query_info_future("unix::mode", NOFOLLOW, PRIO).await {
        Ok(info) => info.attribute_uint32("unix::mode"),
        Err(_) => {
            *failed += 1;
            return Ok(());
        }
    };
    // A folder whose owner is to lose the way into it is changed after what it holds,
    // which could not be reached once it is; one they are to be let into, before.
    let open = ((mode & !folders.1) | folders.0) & 0o500 == 0o500;
    if open && set(dir.clone(), mode, folders).await.is_err() {
        *failed += 1;
    }
    job.set_files_done(job.files_done() + 1);
    job.report(false);
    for (child, info) in children(dir, "standard::type,standard::name,unix::mode").await {
        match info.file_type() {
            gio::FileType::Directory => {
                Box::pin(set_permissions(job, &child, files, folders, failed)).await?
            }
            gio::FileType::SymbolicLink => {
                job.set_files_done(job.files_done() + 1);
            }
            _ => {
                if set(child, info.attribute_uint32("unix::mode"), files)
                    .await
                    .is_err()
                {
                    *failed += 1;
                }
                job.set_files_done(job.files_done() + 1);
                job.report(false);
            }
        }
    }
    if !open && set(dir.clone(), mode, folders).await.is_err() {
        *failed += 1;
    }
    Ok(())
}

fn in_trash(file: &gio::File) -> bool {
    file.uri_scheme().as_deref() == Some("trash")
}

/// All direct children of `dir` with their infos. Enumeration errors yield an empty list.
pub(crate) async fn children(dir: &gio::File, attrs: &str) -> Vec<(gio::File, gio::FileInfo)> {
    let mut out = Vec::new();
    let Ok(en) = dir.enumerate_children_future(attrs, NOFOLLOW, PRIO).await else {
        return out;
    };
    loop {
        match en.next_files_future(64, PRIO).await {
            Ok(infos) if infos.is_empty() => break,
            Ok(infos) => out.extend(infos.into_iter().map(|i| (en.child(&i), i))),
            Err(_) => break,
        }
    }
    out
}

/// Copy or move `src` into `dest_dir` as `dest_name`. Returns the final destination,
/// or `None` if the item was skipped.
async fn transfer_one(
    job: &Job,
    mgr: &JobManager,
    src: &gio::File,
    dest_dir: &gio::File,
    dest_name: &str,
    is_move: bool,
) -> Res<Option<gio::File>> {
    let mut dest = dest_dir.child(dest_name);
    let mut overwrite = false;
    let base_flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
    let verb = if is_move {
        // Translators: fills %v in “Error While %v “%s””.
        gettext("Moving")
    } else {
        // Translators: fills %v in “Error While %v “%s””.
        gettext("Copying")
    };
    // Where the job stood before this item. However the item ends, moved, copied or
    // skipped, the job stands its weight further on, so the total is reached at the end.
    let (files_before, bytes_before) = (job.files_done(), job.bytes_done());
    // A job that counted nothing is measured in items, and keeps no tally of bytes: they
    // would have no total to be part of.
    let counted = job.imp().counted.get();
    let credit = |bytes: u64| {
        if counted {
            job.set_bytes_done(bytes);
        }
    };
    let settle = |(files, bytes): (u64, u64)| {
        job.set_files_done(files_before + files);
        credit(bytes_before + bytes);
        job.report(false);
    };
    loop {
        let flags = if overwrite {
            base_flags | gio::FileCopyFlags::OVERWRITE
        } else {
            base_flags
        };

        let info = match src
            .query_info_future("standard::type,standard::size", NOFOLLOW, PRIO)
            .await
        {
            Ok(i) => i,
            Err(e) => match ask_about(job, mgr, &verb, src, &e).await {
                ErrorChoice::Skip => {
                    settle((1, 0));
                    return Ok(None);
                }
                ErrorChoice::Retry => continue,
                ErrorChoice::Cancel => return Err(Fail::Cancelled),
            },
        };
        let is_dir = info.file_type() == gio::FileType::Directory;
        let size = crate::file_utils::size_of(&info);
        let mut weight = if is_dir {
            let found = job.imp().weights.borrow().get(src.uri().as_str()).copied();
            found.unwrap_or((1, 0))
        } else {
            (1, size)
        };

        // Fast path: a native move (rename) handles whole trees at once. Between
        // filesystems GIO copies a file itself, and says how far it is.
        if is_move {
            let (fut, progress) = src.move_future(&dest, flags, PRIO);
            let progress = progress.for_each(|(cur, _total)| {
                // What it says of a folder is the size of the folder's own entry.
                if !is_dir {
                    credit(bytes_before + cur.max(0) as u64);
                    job.report(false);
                }
                async {}
            });
            let (result, ()) = futures_util::join!(fut, progress);
            if result.is_err() {
                credit(bytes_before);
            }
            match result {
                Ok(()) => {
                    settle(weight);
                    crate::tags::relocate(src, &dest);
                    crate::starred::relocate(src, &dest);
                    crate::bookmarks::relocate(src, &dest);
                    crate::prefs::relocate_hidden_places(src, &dest);
                    crate::folder_model::moved(src, &dest);
                    return Ok(Some(dest));
                }
                Err(e)
                    if e.matches(gio::IOErrorEnum::WouldRecurse)
                        || e.matches(gio::IOErrorEnum::WouldMerge) =>
                {
                    // A folder that has to be gone through item by item after all, in a
                    // job that counted nothing: what it holds is counted now, and added to
                    // the total, so the bar does not run past its own end. Counting it
                    // leaves its weight behind, which is what keeps a retry from counting
                    // the same folder twice.
                    let known = job.imp().weights.borrow().contains_key(src.uri().as_str());
                    if !job.imp().counted.get() && !known {
                        let (mut items, mut bytes) = (0, 0);
                        count_one(job, src, &mut items, &mut bytes).await;
                        job.set_files_total(job.files_total() + items.saturating_sub(1));
                        weight = (items, 0);
                    }
                }
                Err(e) if e.matches(gio::IOErrorEnum::Exists) => {
                    match resolve_conflict(job, mgr, src, &dest, false, true).await? {
                        Step::Skip => {
                            settle(weight);
                            return Ok(None);
                        }
                        Step::Overwrite => overwrite = true,
                        Step::Rename(n) => dest = dest_dir.child(&n),
                    }
                    continue;
                }
                Err(e) if e.matches(gio::IOErrorEnum::Cancelled) => return Err(Fail::Cancelled),
                Err(e) => match ask_about(job, mgr, &verb, src, &e).await {
                    ErrorChoice::Skip => {
                        settle(weight);
                        return Ok(None);
                    }
                    ErrorChoice::Retry => continue,
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                },
            }
        }

        if is_dir {
            match dest.make_directory_future(PRIO).await {
                Ok(()) => {}
                Err(e) if e.matches(gio::IOErrorEnum::Exists) => {
                    let dest_is_dir = file_type(&dest).await == gio::FileType::Directory;
                    if !dest_is_dir || !overwrite {
                        match resolve_conflict(job, mgr, src, &dest, dest_is_dir, true).await? {
                            Step::Skip => {
                                settle(weight);
                                return Ok(None);
                            }
                            Step::Overwrite => {
                                // Replacing a file with a folder: remove the file first.
                                if !dest_is_dir && !delete_or_ask(job, mgr, &verb, &dest).await? {
                                    settle(weight);
                                    return Ok(None);
                                }
                                overwrite = true;
                                continue;
                            }
                            Step::Rename(n) => {
                                dest = dest_dir.child(&n);
                                continue;
                            }
                        }
                    }
                }
                Err(e) => match ask_about(job, mgr, &verb, src, &e).await {
                    ErrorChoice::Skip => {
                        settle(weight);
                        return Ok(None);
                    }
                    ErrorChoice::Retry => continue,
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                },
            }
            job.set_files_done(job.files_done() + 1);
            let mut all_moved = true;
            for (child, cinfo) in children(src, "standard::name").await {
                let r = Box::pin(transfer_one(
                    job,
                    mgr,
                    &child,
                    &dest,
                    &cinfo.name().to_string_lossy(),
                    is_move,
                ))
                .await?;
                all_moved &= r.is_some();
            }
            // What it held has moved; a folder that cannot be removed then stays behind,
            // empty, and says why.
            if is_move && all_moved && delete_or_ask(job, mgr, &verb, src).await? {
                crate::tags::relocate(src, &dest);
                crate::starred::relocate(src, &dest);
                crate::bookmarks::relocate(src, &dest);
                crate::prefs::relocate_hidden_places(src, &dest);
                crate::folder_model::moved(src, &dest);
            }
            return Ok(Some(dest));
        }

        if !overwrite {
            job.imp().in_flight.replace(Some(dest.clone()));
        }
        let (fut, progress) = src.copy_future(&dest, flags, PRIO);
        let progress = progress.for_each(|(cur, _total)| {
            credit(bytes_before + cur.max(0) as u64);
            job.report(false);
            async {}
        });
        let (result, ()) = futures_util::join!(fut, progress);
        job.imp().in_flight.replace(None);
        match result {
            Ok(()) => {
                settle(weight);
                if is_move {
                    // The copy is made; a source that cannot be removed leaves the file in
                    // both places, and it does not count as moved.
                    if !delete_or_ask(job, mgr, &verb, src).await? {
                        return Ok(None);
                    }
                    crate::tags::relocate(src, &dest);
                    crate::starred::relocate(src, &dest);
                    crate::bookmarks::relocate(src, &dest);
                    crate::prefs::relocate_hidden_places(src, &dest);
                    crate::folder_model::moved(src, &dest);
                }
                return Ok(Some(dest));
            }
            Err(e) if e.matches(gio::IOErrorEnum::Exists) => {
                match resolve_conflict(job, mgr, src, &dest, false, true).await? {
                    Step::Skip => {
                        settle(weight);
                        return Ok(None);
                    }
                    Step::Overwrite => overwrite = true,
                    Step::Rename(n) => dest = dest_dir.child(&n),
                }
            }
            Err(e) if e.matches(gio::IOErrorEnum::Cancelled) => return Err(Fail::Cancelled),
            Err(e) => {
                credit(bytes_before);
                match ask_about(job, mgr, &verb, src, &e).await {
                    ErrorChoice::Skip => {
                        settle(weight);
                        return Ok(None);
                    }
                    ErrorChoice::Retry => continue,
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                }
            }
        }
    }
}

enum Step {
    Skip,
    Overwrite,
    Rename(String),
}

async fn resolve_conflict(
    job: &Job,
    mgr: &JobManager,
    src: &gio::File,
    dest: &gio::File,
    is_dir: bool,
    many: bool,
) -> Res<Step> {
    let remembered = {
        let mut slot = job.imp().apply_all.borrow_mut();
        match slot.as_ref() {
            Some(Resolution::Skip | Resolution::Replace) => slot.clone(),
            Some(_) => slot.take(),
            None => None,
        }
    };
    let resolution = match remembered {
        Some(r) => r,
        None => {
            let window = mgr.parent_window(job);
            let waiting = job.waiting();
            let (r, all) = ask_conflict(&window, src, dest, is_dir, many).await;
            drop(waiting);
            if many && all && matches!(r, Resolution::Skip | Resolution::Replace) {
                job.imp().apply_all.replace(Some(r.clone()));
            }
            r
        }
    };
    Ok(match resolution {
        Resolution::Skip => Step::Skip,
        Resolution::Replace => Step::Overwrite,
        Resolution::Rename(n) => Step::Rename(n),
        Resolution::Cancel => return Err(Fail::Cancelled),
    })
}

/// Delete every one of `files` with all they hold, counted first so there is a total to
/// show, and return those that are gone afterwards. Unlinking a file takes the same time
/// whatever it holds, so this one is measured in items, not in bytes.
async fn delete_all(job: &Job, mgr: &JobManager, files: Vec<gio::File>) -> Res<Vec<gio::File>> {
    job.set_files_done(0);
    job.set_bytes_done(0);
    count(job, files.clone()).await;
    job.set_bytes_total(0);
    let mut gone = Vec::new();
    for f in files {
        delete_item(job, mgr, &f).await?;
        // Unless something inside it was skipped and it is still there.
        if !exists(&f).await {
            crate::tags::forget_all(&f);
            crate::starred::forget_all(&f);
            gone.push(f);
        }
    }
    Ok(gone)
}

/// Delete `file` with all it holds.
async fn delete_item(job: &Job, mgr: &JobManager, file: &gio::File) -> Res<()> {
    let is_dir = file_type(file).await == gio::FileType::Directory;
    delete_recursive(job, mgr, file, is_dir).await
}

/// Post-order recursive delete. Each item counts as one, deleted or passed over, so the
/// total is reached at the end.
async fn delete_recursive(job: &Job, mgr: &JobManager, file: &gio::File, is_dir: bool) -> Res<()> {
    // Items inside trash:/// cannot be deleted one by one; gvfs takes a trashed directory
    // as one unit, which is how the counting pass took it as well.
    let is_dir = is_dir && !in_trash(file);
    if is_dir {
        for (child, cinfo) in children(file, "standard::type,standard::name").await {
            let child_is_dir = cinfo.file_type() == gio::FileType::Directory;
            Box::pin(delete_recursive(job, mgr, &child, child_is_dir)).await?;
        }
    }
    // Translators: fills %v in “Error While %v “%s””.
    delete_or_ask(job, mgr, &gettext("Deleting"), file).await?;
    job.set_files_done(job.files_done() + 1);
    job.report(false);
    Ok(())
}

/// Delete `file`, asking what to do when it cannot be. False when the answer was to skip
/// it; one already gone counts as deleted.
async fn delete_or_ask(job: &Job, mgr: &JobManager, verb: &str, file: &gio::File) -> Res<bool> {
    loop {
        match file.delete_future(PRIO).await {
            Ok(()) => return Ok(true),
            Err(e) if e.matches(gio::IOErrorEnum::NotFound) => return Ok(true),
            Err(e) => match ask_about(job, mgr, verb, file, &e).await {
                ErrorChoice::Skip => return Ok(false),
                ErrorChoice::Retry => {}
                ErrorChoice::Cancel => return Err(Fail::Cancelled),
            },
        }
    }
}

/// Type without following symlinks; Unknown when the file is missing or unreadable.
async fn file_type(file: &gio::File) -> gio::FileType {
    file.query_info_future("standard::type", NOFOLLOW, PRIO)
        .await
        .map(|i| i.file_type())
        .unwrap_or(gio::FileType::Unknown)
}

async fn exists(file: &gio::File) -> bool {
    file.query_info_future("standard::type", NOFOLLOW, PRIO)
        .await
        .is_ok()
}

/// Name for a link to `file` in `dir`: the file's own name elsewhere, "Link to x" beside
/// it, then numbered until one is free.
async fn unique_link_name(dir: &gio::File, file: &gio::File) -> String {
    let base = name(file);
    // Translators: name of a symbolic link, as in “Link to report.pdf”.
    let link_to = gettext("Link to %s").replace("%s", &base);
    let beside = file.parent().is_some_and(|p| p.equal(dir));
    if !beside && !exists(&dir.child(&base)).await {
        return base;
    }
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            link_to.clone()
        } else {
            format!("{link_to} ({n})")
        };
        if !exists(&dir.child(&candidate)).await {
            return candidate;
        }
        n += 1;
    }
}

/// "Pasted Image.png", then numbered, first one free in `dir`.
async fn unique_image_name(dir: &gio::File) -> String {
    // Translators: file name given to an image pasted from the clipboard.
    let base = gettext("Pasted Image");
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            format!("{base}.png")
        } else {
            format!("{base} ({n}).png")
        };
        if !exists(&dir.child(&candidate)).await {
            return candidate;
        }
        n += 1;
    }
}

/// "x.txt" -> "x (copy).txt", "x (copy 2).txt", ... first one not present in `dir`.
async fn unique_copy_name(dir: &gio::File, original: &str) -> String {
    let (stem, ext) = match original.rfind('.').filter(|&i| i > 0) {
        Some(i) => (&original[..i], &original[i..]),
        None => (original, ""),
    };
    // Translators: goes into duplicate names, as in “report (copy).pdf”.
    let copy = gettext("copy");
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            format!("{stem} ({copy}){ext}")
        } else {
            format!("{stem} ({copy} {n}){ext}")
        };
        if !exists(&dir.child(&candidate)).await {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests;
