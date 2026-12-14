//! What the desktop makes and takes back: a new folder (Ctrl+Shift+N, New › Folder) or file (New ›
//! a type, as the file list's "New" lists them, `explorer/menu/new_types.rs`), put down where the
//! menu was opened and renamed at once; Ctrl+Z and Ctrl+Y over the desktop's own operations
//! ([`super::history`]); Ctrl+mouse wheel sizes the icons, as on Windows' desktop.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, RenderImage, ScrollEvent, Window};
use rust_i18n::t;

use super::Desk;
use crate::platform::desk as shell_desk;
use crate::platform::types::{FileOp, Undo};
use crate::shell::{NewFill, NewType};

/// How long a new item is waited for before it is renamed (the shell tells of it, the desktop
/// reads its layout).
const NEW_WAIT: Duration = Duration::from_secs(10);

/// How long the types under "New" are listed before they are read again (a program installed
/// meanwhile shows from then on).
const TYPES_KEPT: Duration = Duration::from_mins(10);

/// The size the types' icons are asked for (a menu icon at 200 %).
const TYPE_ICON_PX: u32 = 32;

/// The icon sizes Ctrl+mouse wheel steps through (Windows' small, medium and large are 32, 48 and
/// 96 among them).
// 56 between Medium (48) and 64: a step up from Windows 10's Medium to about the size Windows
// 11's pictures look at it (Artur, 14.12).
const WHEEL_SIZES: [i32; 10] = [32, 40, 48, 56, 64, 80, 96, 128, 192, 256];

/// The least time between two of those steps: a touchpad sends many small turns.
const WHEEL_STEP: Duration = Duration::from_millis(120);

/// The file types "New" lists, read in the background ([`Desk::read_new_types`]).
pub(super) struct NewKinds {
    /// Each type with its icon.
    pub(super) types: Arc<[(NewType, Option<Arc<RenderImage>>)]>,
    /// "Shortcut", when it is known.
    pub(super) shortcut: Option<NewType>,
    read_at: Instant,
}

/// What [`Desk::create_new`] makes.
#[derive(Clone)]
pub(super) enum NewThing {
    Folder,
    File(NewType),
}

/// The engine records no undo for a new folder or file: taking it back is recycling it, once it
/// was `made`.
fn undo_of_new(op: &FileOp, made: bool) -> Option<Undo> {
    let (FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name }) = op else {
        return None;
    };
    made.then(|| Undo::Remove(vec![parent.join(name)]))
}

/// The text document, as the file list makes it when no program registers `.txt` under New.
pub(super) fn text_document() -> NewType {
    NewType {
        ext: ".txt".into(),
        label: t!("menu.new_text_file").into_owned(),
        item_name: Some(t!("ops.new_text_file_name").into_owned()),
        fill: NewFill::Empty,
        rename: true,
        icon: None,
    }
}

impl Desk {
    /// Reads the file types "New" lists, unless they were read lately. Background.
    pub(super) fn read_new_types(&mut self, cx: &mut Context<Self>) {
        if self
            .new_kinds
            .as_ref()
            .is_some_and(|k| k.read_at.elapsed() < TYPES_KEPT)
            || self.new_kinds_since.is_some()
        {
            return;
        }
        self.new_kinds_since = Some(Instant::now());
        let shell = Arc::clone(&self.shell);
        let read = cx.background_executor().spawn(async move {
            let found = shell.new_file_types();
            let icons: Vec<_> = found
                .types
                .iter()
                .map(|kind| shell.type_icon(kind.ext.trim_start_matches('.'), TYPE_ICON_PX))
                .collect();
            (found, icons)
        });
        cx.spawn(async move |this, cx| {
            let (found, icons) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.new_kinds_since = None;
                let types: Vec<_> = found
                    .types
                    .into_iter()
                    .zip(icons)
                    .map(|(kind, icon)| (kind, icon.and_then(crate::media::to_render_image)))
                    .collect();
                this.new_kinds = Some(NewKinds {
                    types: types.into(),
                    shortcut: found.shortcut,
                    read_at: Instant::now(),
                });
                this.refresh_new_row();
                cx.notify();
            });
        })
        .detach();
    }

    /// Makes a new folder or file in the desktop folder under a name not taken there, puts it
    /// down at `at` (the desktop window's client pixels; where the shell puts it when `None`)
    /// and renames it once it is there, unless its type says not to (the shortcut, whose wizard
    /// names it).
    pub(super) fn create_new(
        &mut self,
        thing: NewThing,
        at: Option<(i32, i32)>,
        cx: &mut Context<Self>,
    ) {
        let Some(dest) = shell_desk::desktop_folder() else {
            return;
        };
        let (base, rename) = match &thing {
            NewThing::Folder => (t!("ops.new_folder_name").into_owned(), true),
            NewThing::File(kind) => (
                crate::platform::shell_new::file_stem(
                    kind,
                    &t!("ops.new_file_of_type", kind = kind.label.as_str()),
                ),
                kind.rename,
            ),
        };
        // The items there before, to tell the new one (taken now: a read of the desktop may
        // come before the operation's end).
        let before: HashSet<String> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.to_lowercase())
            .collect();
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let made = cx.background_executor().spawn(async move {
            let taken: HashSet<String> = std::fs::read_dir(&dest).map_or_else(
                |_| HashSet::new(),
                |dir| {
                    dir.flatten()
                        .map(|e| e.file_name().to_string_lossy().to_lowercase())
                        .collect()
                },
            );
            let (op, fill) = match thing {
                NewThing::Folder => (
                    FileOp::NewFolder {
                        name: arke_core::path::unique_name(&base, |n| taken.contains(n)),
                        parent: dest,
                    },
                    None,
                ),
                NewThing::File(kind) => (
                    FileOp::NewFile {
                        name: arke_core::path::unique_file_name(
                            &base,
                            kind.ext.trim_start_matches('.'),
                            |n| taken.contains(n),
                        ),
                        parent: dest,
                    },
                    Some(kind.fill),
                ),
            };
            let (result, undo) = shell.file_op_undoable(&op, owner);
            let made = result.is_ok();
            let undo = undo.or_else(|| undo_of_new(&op, made));
            if made
                && let (Some(fill), FileOp::NewFile { parent, name }) = (fill.as_ref(), &op)
                && !matches!(fill, NewFill::Empty)
                && let Err(err) = shell.fill_new_file(&parent.join(name), fill)
            {
                log::warn!("desktop: the new file wasn't filled: {err:?}");
            }
            (op, undo, made)
        });
        cx.spawn(async move |this, cx| {
            let (op, undo, made) = made.await;
            let _ = this.update(cx, |this, cx| {
                let path = match &op {
                    FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                        Some((parent.join(name), name.clone()))
                    }
                    _ => None,
                };
                this.note_done(op, undo);
                if made && let Some((path, name)) = path {
                    if let Some(at) = at {
                        this.land_here(name, at, before);
                    }
                    if rename {
                        this.rename_new =
                            Some((path.to_string_lossy().to_lowercase(), Instant::now()));
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// The item `name` the desktop is about to get goes to `at` once it is there (as files let
    /// go there do, `Desk::place_landing`).
    fn land_here(&mut self, name: String, at: (i32, i32), before: HashSet<String>) {
        // Files let go from another program are still being placed: they keep their landing,
        // and the new item goes where the shell puts it.
        if self.landing.is_some() {
            return;
        }
        self.landing = Some((
            shell_desk::Landing {
                names: vec![name],
                at,
                when: Instant::now(),
                placed: 0,
            },
            before,
        ));
    }

    /// The layout was read: a new item waited for is selected and renamed once it is there
    /// (on the next frame, which has the window).
    pub(super) fn rename_if_new(&mut self) {
        let Some((path, when)) = self.rename_new.take() else {
            return;
        };
        if let Some(item) = self
            .layout
            .items
            .iter()
            .find(|i| i.parsing.to_lowercase() == path)
        {
            self.pick.select_only(&item.parsing);
            self.rename_soon = Some(item.parsing.clone());
        } else if when.elapsed() < NEW_WAIT {
            self.rename_new = Some((path, when));
        }
    }

    /// An operation of the desktop's went through the shell: it can be undone.
    pub(super) fn note_done(&mut self, op: FileOp, undo: Option<Undo>) {
        match undo {
            Some(undo) => self.history.done(op, undo),
            None => self.history.not_recorded(),
        }
    }

    /// Ctrl+Z: the desktop's last operation undone, off the UI thread.
    pub(super) fn undo_last(&mut self, cx: &mut Context<Self>) {
        let Some((op, undo)) = self.history.take_undo() else {
            return;
        };
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let done = cx.background_executor().spawn(async move {
            let undone = shell.undo(&undo, owner);
            if let Err(err) = &undone {
                log::warn!("desktop: undo failed: {err:?}");
            }
            let again = crate::shell::redo_of(&op, &undo);
            (undone.is_ok(), again, op, undo)
        });
        cx.spawn(async move |this, cx| {
            let (undone, again, op, undo) = done.await;
            let _ = this.update(cx, |this, cx| {
                if undone {
                    this.history.undone(again);
                } else {
                    this.history.undo_failed(op, undo);
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Ctrl+Y (Ctrl+Shift+Z): the last undone operation done again, off the UI thread.
    pub(super) fn redo_last(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.history.take_redo() else {
            return;
        };
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let done = cx.background_executor().spawn(async move {
            let (result, undo) = shell.file_op_undoable(&op, owner);
            if let Err(err) = &result {
                log::warn!("desktop: redo failed: {err:?}");
            }
            let undo = undo.or_else(|| undo_of_new(&op, result.is_ok()));
            (op, undo)
        });
        cx.spawn(async move |this, cx| {
            let (op, undo) = done.await;
            let _ = this.update(cx, |this, cx| {
                this.history.redo_ended(op, undo);
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Ctrl+mouse wheel over the desktop: the icons a size larger (wheel away) or smaller, as on
    /// Windows' desktop.
    pub(super) fn wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.modifiers.control || self.wheel_at.is_some_and(|t| t.elapsed() < WHEEL_STEP) {
            return;
        }
        let turn = event.delta.pixel_delta(gpui::px(16.)).y;
        if turn == gpui::px(0.) {
            return;
        }
        let now = self.layout.icon_size;
        let Some(next) = next_icon_size(now, turn > gpui::px(0.)) else {
            return;
        };
        self.wheel_at = Some(Instant::now());
        Self::change_view(cx, move || shell_desk::set_icon_size(next));
        cx.stop_propagation();
    }
}

/// The icon size after `now` one step up or down [`WHEEL_SIZES`]; `None` at either end. A size
/// between two steps goes to the next one that way.
fn next_icon_size(now: i32, up: bool) -> Option<i32> {
    if up {
        WHEEL_SIZES.iter().copied().find(|&s| s > now)
    } else {
        WHEEL_SIZES.iter().rev().copied().find(|&s| s < now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ctrl+wheel steps through the sizes, from in between to the next, and stops at the ends.
    #[test]
    fn the_wheel_steps_the_icon_size() {
        assert_eq!(next_icon_size(48, true), Some(56));
        assert_eq!(next_icon_size(56, true), Some(64));
        assert_eq!(next_icon_size(48, false), Some(40));
        assert_eq!(
            next_icon_size(50, false),
            Some(48),
            "between two goes to the next"
        );
        assert_eq!(next_icon_size(256, true), None);
        assert_eq!(next_icon_size(32, false), None);
        assert_eq!(next_icon_size(16, true), Some(32));
    }
}
