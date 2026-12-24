//! Deleting, trashing, restoring and undoing as background jobs
//! ([`crate::fileops::spawn_task`]): a big folder or a full trash must not freeze the
//! window, and each can be cancelled.

use std::io;
use std::path::{Path, PathBuf};

use crate::app_dialogs::file_name;
use crate::fileops::{measure, move_item, remove_tree, JobResult, TaskCtx};
use crate::trash;

/// `(where it is now, where it was)`.
pub type Moved = (PathBuf, PathBuf);

fn add_dir(res: &mut JobResult, path: &Path) {
    if let Some(dir) = path.parent() {
        if !res.dirs.iter().any(|d| d == dir) {
            res.dirs.push(dir.to_path_buf());
        }
    }
}

fn start_item(ctx: &mut TaskCtx, path: &Path) {
    ctx.progress.current = file_name(path);
    ctx.report(false);
}

/// "name" for one item, "n items" for more.
fn label(res: &JobResult) -> String {
    match &res.first {
        Some(p) if res.count == 1 => file_name(p),
        _ => vexel_i18n::tf("files.props.n_items", &[("count", &res.count.to_string())]),
    }
}

/// The status line if everything went well; errors have their own.
fn summarize(res: &mut JobResult, text: impl FnOnce(&JobResult) -> String) {
    if res.count > 0 && res.errors.is_empty() {
        res.summary = Some(text(res));
    }
}

/// Deletes `paths` for good. Items of a trash also lose their `.trashinfo`.
pub fn delete(paths: &[PathBuf], ctx: &mut TaskCtx) -> JobResult {
    let mut res = JobResult::default();
    let cancel = ctx.cancel_flag();
    for p in paths {
        ctx.progress.total_items += measure(p, &cancel).1;
    }
    for p in paths {
        if ctx.cancelled() {
            break;
        }
        start_item(ctx, p);
        add_dir(&mut res, p);
        match remove_tree(p, ctx) {
            Ok(()) => {
                if p.parent().is_some_and(trash::is_trash_files_dir) {
                    trash::drop_info(p);
                }
                res.count += 1;
                res.first.get_or_insert_with(|| p.clone());
            }
            Err(_) if ctx.cancelled() => break,
            Err(e) => res.errors.push(vexel_i18n::tf(
                "files.err.delete_failed",
                &[("error", &format!("{}: {e}", file_name(p)))],
            )),
        }
    }
    res.cancelled = ctx.cancelled();
    summarize(&mut res, |r| {
        vexel_i18n::tf("files.status.deleted_permanent", &[("name", &label(r))])
    });
    res.first = None;
    res
}

pub fn empty_trash(ctx: &mut TaskCtx) -> JobResult {
    let mut res = JobResult {
        dirs: trash::all_trash_dirs()
            .into_iter()
            .map(|t| t.files)
            .collect(),
        ..Default::default()
    };
    let cancel = ctx.cancel_flag();
    for d in &res.dirs {
        // Without the folder itself.
        ctx.progress.total_items += measure(d, &cancel).1.saturating_sub(1);
    }
    let (count, err) = trash::empty_all(&mut |p| {
        start_item(ctx, p);
        remove_tree(p, ctx)
    });
    res.count = count;
    res.cancelled = ctx.cancelled();
    res.errors.extend(err);
    if res.errors.is_empty() {
        res.summary = Some(vexel_i18n::tf(
            "files.trash.emptied",
            &[("count", &count.to_string())],
        ));
    }
    res
}

/// Moves `paths` to the trash.
pub fn trash(paths: &[PathBuf], ctx: &mut TaskCtx) -> JobResult {
    let mut res = JobResult::default();
    ctx.progress.total_items = paths.len();
    for p in paths {
        if ctx.cancelled() {
            break;
        }
        if std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            continue; // gone already (the key was pressed twice)
        }
        start_item(ctx, p);
        add_dir(&mut res, p);
        match trash::trash(p, &mut |src, dst| move_item(src, dst, ctx)) {
            Ok(at) => {
                add_dir(&mut res, &at);
                res.count += 1;
                res.first.get_or_insert_with(|| p.clone());
                res.trashed.push((at, p.clone()));
            }
            Err(_) if ctx.cancelled() => break,
            Err(e) => res.errors.push(e),
        }
    }
    res.cancelled = ctx.cancelled();
    summarize(&mut res, |r| {
        vexel_i18n::tf("files.status.trashed", &[("name", &label(r))])
    });
    res.first = None;
    res
}

/// Puts trashed `items` back where they came from.
pub fn restore(items: &[PathBuf], ctx: &mut TaskCtx) -> JobResult {
    let mut res = JobResult::default();
    ctx.progress.total_items = items.len();
    for p in items {
        if ctx.cancelled() {
            break;
        }
        start_item(ctx, p);
        add_dir(&mut res, p);
        match trash::restore(p, &mut |src, dst| move_item(src, dst, ctx)) {
            Ok(to) => {
                add_dir(&mut res, &to);
                res.count += 1;
                res.first.get_or_insert(to);
            }
            Err(_) if ctx.cancelled() => break,
            Err(e) => res.errors.push(e),
        }
    }
    res.cancelled = ctx.cancelled();
    summarize(&mut res, |r| match &r.first {
        Some(p) if r.count == 1 => vexel_i18n::tf(
            "files.trash.restored_one",
            &[
                ("name", &file_name(p)),
                ("dir", &p.parent().map(trash::tilde).unwrap_or_default()),
            ],
        ),
        _ => vexel_i18n::tf("files.trash.restored", &[("count", &r.count.to_string())]),
    });
    res.first = None;
    res
}

/// Undoes a move or a trashing, last item first. What a cancel leaves undone is
/// returned in [`JobResult::moved`] / [`JobResult::trashed`], so it can be undone later.
pub fn undo(mut pairs: Vec<Moved>, from_trash: bool, ctx: &mut TaskCtx) -> JobResult {
    let mut res = JobResult::default();
    ctx.progress.total_items = pairs.len();
    while let Some((cur, orig)) = pairs.pop() {
        if ctx.cancelled() {
            pairs.push((cur, orig));
            break;
        }
        start_item(ctx, &orig);
        add_dir(&mut res, &cur);
        add_dir(&mut res, &orig);
        let mut mv = |src: &Path, dst: &Path| move_item(src, dst, ctx);
        let moved = if from_trash {
            trash::restore_to(&cur, &orig, &mut mv).map(|_| ())
        } else {
            mv(&cur, &orig).map_err(|e| format!("{}: {e}", file_name(&orig)))
        };
        match moved {
            Ok(()) => res.count += 1,
            Err(_) if ctx.cancelled() => {
                pairs.push((cur, orig));
                break;
            }
            Err(e) => res.errors.push(e),
        }
    }
    res.cancelled = ctx.cancelled();
    if from_trash {
        res.trashed = pairs;
    } else {
        res.moved = pairs;
    }
    summarize(&mut res, |_| vexel_i18n::t("ux.btn_undo"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::atomic::Ordering;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vexel-tasks-{tag}-{}", std::process::id()));
        let _ = crate::fs_ops::remove_dir_all_force(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn ctx() -> TaskCtx {
        crate::fileops::test_task_ctx(std::sync::mpsc::channel().0)
    }

    #[test]
    fn deletes_trees_but_not_what_links_point_to() {
        let root = tmpdir("delete");
        let tree = root.join("tree");
        fs::create_dir_all(tree.join("ro/inner")).unwrap();
        fs::create_dir_all(root.join("keep")).unwrap();
        fs::write(root.join("keep/f"), "x").unwrap();
        fs::write(tree.join("ro/inner/f"), "x").unwrap();
        fs::write(tree.join("g"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("keep"), tree.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("keep"), root.join("toplink")).unwrap();
        // Deeper than file descriptors are kept open for.
        let mut deep = tree.clone();
        for _ in 0..150 {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        for (d, mode) in [("ro/inner", 0o555), ("ro", 0o500)] {
            fs::set_permissions(tree.join(d), fs::Permissions::from_mode(mode)).unwrap();
        }
        let mut ctx = ctx();
        let paths = [tree.clone(), root.join("toplink"), root.join("missing")];
        let res = delete(&paths, &mut ctx);
        assert_eq!((res.count, res.errors.len()), (2, 1), "{:?}", res.errors);
        assert_eq!(res.dirs, std::slice::from_ref(&root));
        assert!(!tree.exists());
        assert!(fs::symlink_metadata(root.join("toplink")).is_err());
        assert_eq!(fs::read_to_string(root.join("keep/f")).unwrap(), "x");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_stops_a_delete_and_an_undo() {
        let root = tmpdir("cancel");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/f"), "x").unwrap();
        let mut ctx = ctx();
        ctx.cancel_flag().store(true, Ordering::SeqCst);
        let res = delete(&[root.join("a")], &mut ctx);
        assert!(res.cancelled && res.count == 0);
        assert!(root.join("a/b/f").exists());
        // What was not undone comes back, in the same order.
        let pairs = vec![
            (root.join("a"), root.join("x")),
            (root.join("b"), root.join("y")),
        ];
        let res = undo(pairs.clone(), false, &mut ctx);
        assert!(res.cancelled);
        assert_eq!(res.moved, pairs);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undoes_a_move_also_from_another_drive() {
        let root = tmpdir("undo");
        let mut places = vec![root.join("other")];
        let shm = Path::new("/dev/shm").join(format!("vexel-tasks-undo-{}", std::process::id()));
        if fs::create_dir_all(&shm).is_ok() {
            places.push(shm);
        }
        for at in &places {
            fs::create_dir_all(at.join("d")).unwrap();
            fs::write(at.join("d/f"), "x").unwrap();
            let mode = fs::metadata(at.join("d")).unwrap().mode();
            let pairs = vec![(at.join("d"), root.join("d"))];
            let mut ctx = ctx();
            let res = undo(pairs, false, &mut ctx);
            assert!(res.errors.is_empty(), "{:?}", res.errors);
            assert_eq!(fs::read_to_string(root.join("d/f")).unwrap(), "x");
            assert_eq!(fs::metadata(root.join("d")).unwrap().mode(), mode);
            assert!(!at.join("d").exists());
            // Never over something that is there by now.
            fs::create_dir_all(at.join("d")).unwrap();
            let res = undo(vec![(at.join("d"), root.join("d"))], false, &mut ctx);
            assert_eq!(res.errors.len(), 1);
            assert!(at.join("d").exists() && root.join("d/f").exists());
            fs::remove_dir_all(root.join("d")).unwrap();
            let _ = fs::remove_dir_all(at);
        }
        let _ = fs::remove_dir_all(&root);
    }
}
