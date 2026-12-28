//! Background deletion. Symlinks are never followed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use super::model::{Kind, SelectedItem};

pub enum DeleteMsg {
    Progress { done: usize, path: PathBuf },
    Finished(Report),
}

pub struct Failure {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Default)]
pub struct Report {
    pub deleted: usize,
    pub failures: Vec<Failure>,
}

/// A deletion in progress.
pub struct Deletion {
    pub rx: Receiver<DeleteMsg>,
    /// Everything the batch was asked to remove, for cache invalidation.
    pub paths: Vec<PathBuf>,
    pub done: usize,
    pub current: PathBuf,
}

impl Deletion {
    pub fn start(items: Vec<SelectedItem>) -> Self {
        let paths = items.iter().map(|i| i.path.clone()).collect();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let report = run(&items, &tx);
            let _ = tx.send(DeleteMsg::Finished(report));
        });
        Self {
            rx,
            paths,
            done: 0,
            current: PathBuf::new(),
        }
    }
}

fn run(items: &[SelectedItem], tx: &Sender<DeleteMsg>) -> Report {
    let mut report = Report::default();
    for (done, item) in items.iter().enumerate() {
        let progress = |path: &Path| {
            let path = path.to_path_buf();
            let _ = tx.send(DeleteMsg::Progress { done, path });
        };
        progress(&item.path);
        let result = if item.is_refused() {
            Err(io::Error::other("protected system location"))
        } else if item.contents_only {
            empty_dir(&item.path, &mut report, &progress)
        } else {
            remove(&item.path, Some(item.kind)).map(|()| report.deleted += 1)
        };
        if let Err(err) = result {
            report.failures.push(Failure {
                path: item.path.clone(),
                reason: err.to_string(),
            });
        }
    }
    report
}

/// Removes one path. `expected` is what the review screen showed; if something
/// else has taken its place since, it is left alone.
fn remove(path: &Path, expected: Option<Kind>) -> io::Result<()> {
    let file_type = fs::symlink_metadata(path)?.file_type();
    let kind = Kind::of(file_type);
    if expected.is_some_and(|e| e != kind) {
        return Err(io::Error::other("changed since it was reviewed"));
    }
    match kind {
        Kind::Dir => fs::remove_dir_all(path),
        Kind::Link => remove_link(path, file_type),
        Kind::File | Kind::Other => fs::remove_file(path),
    }
}

#[cfg(windows)]
fn remove_link(path: &Path, file_type: fs::FileType) -> io::Result<()> {
    // Windows has two kinds of links, each with its own removal call.
    if std::os::windows::fs::FileTypeExt::is_symlink_file(&file_type) {
        fs::remove_file(path)
    } else {
        fs::remove_dir(path)
    }
}

#[cfg(not(windows))]
fn remove_link(path: &Path, _: fs::FileType) -> io::Result<()> {
    fs::remove_file(path)
}

/// Removes everything inside `dir` but not `dir` itself, carrying on past
/// entries that can't be removed (other users' files in `/tmp`, for example).
fn empty_dir(dir: &Path, report: &mut Report, progress: &dyn Fn(&Path)) -> io::Result<()> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other("changed since it was reviewed"));
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        progress(&path);
        match remove(&path, None) {
            Ok(()) => report.deleted += 1,
            Err(err) => report.failures.push(Failure {
                path,
                reason: err.to_string(),
            }),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::model::Size;
    use crate::tui::testutil::TempDir;

    fn item(path: PathBuf, kind: Kind, contents_only: bool) -> SelectedItem {
        SelectedItem {
            path,
            kind,
            size: Size::Known(0),
            contents_only,
        }
    }

    fn run_now(items: &[SelectedItem]) -> Report {
        run(items, &mpsc::channel().0)
    }

    #[test]
    fn removes_files_and_trees_and_reports_why_something_failed() {
        let tmp = TempDir::new("del");
        tmp.file("dir/sub/x", 1);
        tmp.file("file", 1);
        tmp.file("keep", 1);
        let report = run_now(&[
            item(tmp.path().join("dir"), Kind::Dir, false),
            item(tmp.path().join("missing"), Kind::File, false),
            item(tmp.path().join("file"), Kind::File, false),
        ]);
        assert_eq!(report.deleted, 2);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].path, tmp.path().join("missing"));
        assert!(!report.failures[0].reason.is_empty());
        assert!(!tmp.path().join("dir").exists());
        assert!(tmp.path().join("keep").exists());
    }

    #[test]
    fn contents_only_keeps_the_directory() {
        let tmp = TempDir::new("del-contents");
        tmp.file("root/a/x", 1);
        tmp.file("root/b", 1);
        let root = tmp.path().join("root");
        let report = run_now(&[item(root.clone(), Kind::Dir, true)]);
        assert_eq!((report.deleted, report.failures.len()), (2, 0));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn refuses_when_the_target_changed_kind() {
        let tmp = TempDir::new("del-kind");
        tmp.file("now-a-dir/x", 1);
        let path = tmp.path().join("now-a-dir");
        let report = run_now(&[item(path.clone(), Kind::File, false)]);
        assert_eq!((report.deleted, report.failures.len()), (0, 1));
        assert!(path.join("x").exists());
    }

    #[cfg(unix)]
    #[test]
    fn continues_past_entries_that_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("del-partial");
        tmp.file("root/locked/x", 1);
        tmp.file("root/a", 1);
        tmp.file("root/z", 1);
        let root = tmp.path().join("root");
        let locked = root.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let report = run_now(&[item(root.clone(), Kind::Dir, true)]);
        if locked.exists() {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!((report.deleted, report.failures.len()), (2, 1));
            assert_eq!(report.failures[0].path, locked);
        }
        assert!(!root.join("a").exists() && !root.join("z").exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_removed_without_touching_their_target() {
        let tmp = TempDir::new("del-link");
        tmp.file("target/x", 1);
        tmp.file("root/plain", 1);
        let target = tmp.path().join("target");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        std::os::unix::fs::symlink(&target, tmp.path().join("root/inner")).unwrap();
        let report = run_now(&[
            item(link.clone(), Kind::Link, false),
            item(tmp.path().join("root"), Kind::Dir, true),
        ]);
        assert!(report.failures.is_empty());
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(target.join("x").exists());
    }
}
