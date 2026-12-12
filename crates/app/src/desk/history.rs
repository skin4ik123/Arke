//! Ctrl+Z and Ctrl+Y on the desktop: its own file operations (paste, files let go on a folder or
//! the Recycle Bin, Delete, rename, a new folder or file) undone and redone through the shell, as
//! on Windows' desktop. The desktop's alone: the file list's history lives in Prostor's own
//! process.

use std::path::{Path, PathBuf};

use crate::platform::types::{FileOp, PutBack, Undo};

/// How many operations can be undone.
const KEPT: usize = 30;

/// What was done and how to take it back, newest last; what was undone and how to do it again.
#[derive(Default)]
pub(super) struct History {
    undo: Vec<(FileOp, Undo)>,
    redo: Vec<FileOp>,
    /// An undo or a redo is running: another waits for it to end (Ctrl+Z pressed twice quickly
    /// would otherwise run two at once).
    busy: bool,
}

impl History {
    /// An operation done anew: it can be undone, and what was undone before can't be redone
    /// any more (as in every editor). One that changed nothing isn't kept.
    pub(super) fn done(&mut self, op: FileOp, undo: Undo) {
        self.redo.clear();
        self.keep(op, undo);
    }

    fn keep(&mut self, op: FileOp, undo: Undo) {
        if undo.is_empty() {
            return;
        }
        self.undo.push((op, undo));
        if self.undo.len() > KEPT {
            self.undo.remove(0);
        }
    }

    /// The newest operation, taken for undoing; none while an undo or a redo runs.
    pub(super) fn take_undo(&mut self) -> Option<(FileOp, Undo)> {
        if self.busy {
            return None;
        }
        let taken = self.undo.pop();
        self.busy = taken.is_some();
        taken
    }

    /// The newest undone operation, taken for doing again; none while an undo or a redo runs.
    pub(super) fn take_redo(&mut self) -> Option<FileOp> {
        if self.busy {
            return None;
        }
        let taken = self.redo.pop();
        self.busy = taken.is_some();
        taken
    }

    /// An operation was undone: `again` does it again (`None`: it can't be, a permanent delete).
    pub(super) fn undone(&mut self, again: Option<FileOp>) {
        self.busy = false;
        if let Some(op) = again {
            self.redo.push(op);
        }
    }

    /// An undo failed: it stays the newest, to be tried again.
    pub(super) fn undo_failed(&mut self, op: FileOp, undo: Undo) {
        self.busy = false;
        self.undo.push((op, undo));
    }

    /// A redo ended: done (`undo`, it can be undone again) or failed (it stays to be redone).
    pub(super) fn redo_ended(&mut self, op: FileOp, undo: Option<Undo>) {
        self.busy = false;
        match undo {
            Some(undo) => self.keep(op, undo),
            None => self.redo.push(op),
        }
    }

    /// Something was done that can't be undone: what was undone before can't be redone over it.
    pub(super) fn not_recorded(&mut self) {
        self.redo.clear();
    }

    /// Whether Ctrl+Z has something to undo.
    pub(super) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
}

/// How to undo renaming the file `before` (a path) to `after` (its new path), and the operation
/// that does it again; `None` for items that aren't files (the Recycle Bin, This PC).
pub(super) fn rename_record(before: &str, after: &str) -> Option<(FileOp, Undo)> {
    let (before, after) = (Path::new(before), Path::new(after));
    if !before.is_absolute() || !after.is_absolute() || before == after {
        return None;
    }
    let parent: PathBuf = before.parent()?.to_path_buf();
    let old_name = before.file_name()?.to_string_lossy().into_owned();
    let new_name = after.file_name()?.to_string_lossy().into_owned();
    Some((
        FileOp::Rename {
            path: before.to_path_buf(),
            new_name,
        },
        Undo::PutBack(vec![PutBack {
            now: after.to_string_lossy().into_owned(),
            parent,
            name: old_name,
        }]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn created(path: &str) -> (FileOp, Undo) {
        (
            FileOp::NewFolder {
                parent: PathBuf::from(r"C:\Users\a\Desktop"),
                name: path.to_owned(),
            },
            Undo::Remove(vec![PathBuf::from(r"C:\Users\a\Desktop").join(path)]),
        )
    }

    /// Undo takes the newest first; an undone operation can be redone until something new is done.
    #[test]
    fn undo_then_redo_then_something_new() {
        let mut history = History::default();
        let (op, undo) = created("one");
        history.done(op.clone(), undo);
        assert!(history.can_undo());
        let (taken, _) = history.take_undo().expect("one to undo");
        assert_eq!(taken, op);
        assert!(!history.can_undo());
        assert!(history.take_redo().is_none(), "nothing while the undo runs");
        history.undone(Some(taken.clone()));
        assert_eq!(history.take_redo(), Some(taken.clone()));
        history.redo_ended(taken.clone(), None);
        assert_eq!(
            history.take_redo(),
            Some(taken.clone()),
            "a failed redo stays"
        );
        history.undone(Some(taken));
        let (two, undo) = created("two");
        history.done(two, undo);
        assert_eq!(history.take_redo(), None, "something new drops the redo");
    }

    /// A redo keeps what else can be redone; an operation that changed nothing isn't kept; the
    /// oldest go past the limit.
    #[test]
    fn redo_keeps_the_rest_and_the_history_is_bounded() {
        let mut history = History::default();
        let (a, undo_a) = created("a");
        let (b, undo_b) = created("b");
        history.undone(Some(a.clone()));
        history.undone(Some(b.clone()));
        let again = history.take_redo().expect("b");
        assert_eq!(again, b);
        history.redo_ended(again, Some(undo_b));
        let again = history.take_redo().expect("a stays redoable");
        assert_eq!(again, a);
        history.redo_ended(again, Some(undo_a));
        assert_eq!(history.take_undo().map(|(op, _)| op), Some(a));
        history.undone(None);
        assert_eq!(history.take_undo().map(|(op, _)| op), Some(b));
        history.undone(None);
        history.done(created("c").0, Undo::Remove(Vec::new()));
        assert!(history.take_undo().is_none(), "the empty one wasn't kept");
        for n in 0..KEPT + 5 {
            let (op, undo) = created(&n.to_string());
            history.done(op, undo);
        }
        let mut count = 0;
        while history.take_undo().is_some() {
            count += 1;
            history.undone(None);
        }
        assert_eq!(count, KEPT);
    }

    /// A failed undo stays the newest; something not recorded drops what could be redone.
    #[test]
    fn a_failed_undo_stays_and_unrecorded_work_drops_the_redo() {
        let mut history = History::default();
        let (op, undo) = created("one");
        history.done(op.clone(), undo);
        let (taken, back) = history.take_undo().unwrap();
        history.undo_failed(taken, back);
        assert_eq!(history.take_undo().map(|(o, _)| o), Some(op.clone()));
        history.undone(Some(op));
        history.not_recorded();
        assert!(history.take_redo().is_none());
    }

    /// A renamed file goes back under its old name; items that aren't files aren't recorded.
    #[test]
    fn a_rename_is_undone_under_the_old_name() {
        let (op, undo) =
            rename_record(r"C:\Users\a\Desktop\old.txt", r"C:\Users\a\Desktop\new.txt").unwrap();
        assert_eq!(
            op,
            FileOp::Rename {
                path: PathBuf::from(r"C:\Users\a\Desktop\old.txt"),
                new_name: "new.txt".into(),
            }
        );
        assert_eq!(
            undo,
            Undo::PutBack(vec![PutBack {
                now: r"C:\Users\a\Desktop\new.txt".into(),
                parent: PathBuf::from(r"C:\Users\a\Desktop"),
                name: "old.txt".into(),
            }])
        );
        assert!(rename_record("::{645FF040-5081-101B-9F08-00AA002F954E}", "x").is_none());
        assert!(rename_record(r"C:\a\b.txt", r"C:\a\b.txt").is_none());
    }
}
