//! What the desktop makes and takes back: a new folder (Ctrl+Shift+N, New › Folder) or file (New ›
//! a type, as the file list's "New" lists them, `explorer/menu/new_types.rs`), put down where the
//! menu was opened and renamed at once; Ctrl+Z and Ctrl+Y over the desktop's own operations
//! ([`super::history`]); Ctrl+mouse wheel sizes the icons, as on Windows' desktop.

use std::collections::{HashMap, HashSet};
use std::path::Path;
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

/// An item in the desktop folders that the shell's view doesn't list yet (in a slow PC it learns
/// of a new file seconds later): shown meanwhile, as long as it is there, and put where it stood
/// once the shell lists it (one the desktop made).
pub(super) struct Coming {
    pub(super) item: shell_desk::DeskItem,
}

/// Keys typed between Ctrl+Shift+N (or New › ...) and the new item's name box opening: they are
/// the name, as on the shell's desktop, not letters finding another item.
pub(super) struct NewKeys {
    since: Instant,
    text: String,
    /// Enter: the name is taken as soon as the box opens.
    enter: bool,
    /// Escape: the name stays.
    cancel: bool,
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
        // The new item alone is selected once it is there, as on the shell's desktop (a Delete
        // pressed meanwhile doesn't take what was selected before).
        self.pick.clear();
        cx.notify();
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
        self.new_keys = rename.then(|| NewKeys {
            since: Instant::now(),
            text: String::new(),
            enter: false,
            cancel: false,
        });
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
            // The item as the shell's view will list it, to show until it does, and its icon's
            // stamp.
            let item = match &op {
                FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } if made => {
                    let path = parent.join(name);
                    shell_desk::item_at(&path.to_string_lossy(), (0, 0))
                        .map(|item| (item, super::cache::stamp_of(std::fs::metadata(&path))))
                }
                _ => None,
            };
            (op, undo, made, item)
        });
        cx.spawn(async move |this, cx| {
            let (op, undo, made, item) = made.await;
            let _ = this.update(cx, |this, cx| {
                this.new_made(op, undo, (made, item), (at, rename, before), cx);
            });
        })
        .detach();
    }

    /// The new item `op` was made or not (`made`, with the item as the shell will list it when
    /// that was read): it shows at once where it goes, and its name box opens when
    /// `rename`. `wanted` holds where the menu was opened, whether to rename, and the items there
    /// before.
    fn new_made(
        &mut self,
        op: FileOp,
        undo: Option<Undo>,
        made: (bool, Option<(shell_desk::DeskItem, u64)>),
        wanted: (Option<(i32, i32)>, bool, HashSet<String>),
        cx: &mut Context<Self>,
    ) {
        let (at, rename, before) = wanted;
        let path = match &op {
            FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                Some((parent.join(name), name.clone()))
            }
            _ => None,
        };
        self.note_done(op, undo);
        let (made, item) = made;
        if !made || !rename {
            self.new_keys = None;
        }
        if made && let Some((path, name)) = path {
            let parsing = path.to_string_lossy().into_owned();
            let spot = self.spot_for_new(at, &parsing);
            let coming = self
                .coming
                .iter()
                .any(|c| c.item.parsing.eq_ignore_ascii_case(&parsing));
            let shown = self
                .layout
                .items
                .iter_mut()
                .find(|i| i.parsing.eq_ignore_ascii_case(&parsing));
            match (shown, item) {
                // Shown since it came (a read of the desktop between): it moves where it goes.
                (Some(shown), _) if coming => {
                    shown.at = spot;
                    for c in &mut self.coming {
                        if c.item.parsing.eq_ignore_ascii_case(&parsing) {
                            c.item.at = spot;
                        }
                    }
                }
                (None, Some((mut item, stamp))) => {
                    item.at = spot;
                    let stamps = HashMap::from([(item.parsing.clone(), stamp)]);
                    self.layout.items.push(item.clone());
                    self.coming.push(Coming { item });
                    self.read_icons(stamps, &HashSet::new(), cx);
                }
                // The shell lists it already (it is placed where it goes, `land_here`), or it
                // wasn't read.
                _ => {}
            }
            self.land_here(name, spot, before);
            if rename {
                self.rename_new = Some((path.to_string_lossy().to_lowercase(), Instant::now()));
                self.rename_if_new();
            }
        }
        cx.notify();
        self.reload(cx);
    }

    /// Where a new item stands: under the pointer the menu was opened at (`at`, the window's
    /// client pixels), on the grid; else in the first free place, as the shell puts it.
    fn spot_for_new(&self, at: Option<(i32, i32)>, parsing: &str) -> (i32, i32) {
        let icon = i32::try_from(self.icon_px).unwrap_or(48).max(1);
        if let Some(at) = at {
            let area = self.icon_area(at);
            let corner = (
                (at.0 - icon / 2).clamp(area.left, area.right.max(area.left)),
                (at.1 - icon / 2).clamp(area.top, area.bottom.max(area.top)),
            );
            return self
                .on_grid(vec![(parsing.to_owned(), corner)])
                .first()
                .map_or(corner, |(_, spot)| *spot);
        }
        let near = self.main_corner();
        let others: Vec<(i32, i32)> = self
            .layout
            .items
            .iter()
            .filter(|i| !i.parsing.eq_ignore_ascii_case(parsing))
            .map(|i| i.at)
            .collect();
        super::first_free_place(&others, self.layout.spacing, self.icon_area(near))
    }

    /// The main screen's work area's corner, in the window's client pixels.
    fn main_corner(&self) -> (i32, i32) {
        shell_desk::screens()
            .iter()
            .find(|s| s.primary)
            .zip(shell_desk::client_origin(self.view))
            .map_or((0, 0), |(screen, (ox, oy))| {
                (screen.work.0 - ox, screen.work.1 - oy)
            })
    }

    /// Items the shell still lists that aren't there any more (`gone`) go at once. Where they
    /// stood, for items that came meanwhile.
    pub(super) fn drop_gone(&mut self, gone: &HashSet<String>) -> Vec<(i32, i32)> {
        let mut freed = Vec::new();
        if gone.is_empty() {
            return freed;
        }
        self.layout.items.retain(|item| {
            let is_gone = gone.contains(&item.parsing.to_lowercase());
            if is_gone {
                freed.push(item.at);
            }
            !is_gone
        });
        let went: Vec<String> = self
            .coming
            .iter()
            .filter(|c| gone.contains(&c.item.parsing.to_lowercase()))
            .map(|c| c.item.parsing.clone())
            .collect();
        for parsing in &went {
            self.forget_landing(parsing);
        }
        self.coming
            .retain(|c| !gone.contains(&c.item.parsing.to_lowercase()));
        freed
    }

    /// The item `parsing`, made here and waited for to be placed, went (deleted, renamed
    /// elsewhere): nothing to place. Else an item of that name coming back (Ctrl+Z) would wait for
    /// the shell, as one let go from another program does.
    fn forget_landing(&mut self, parsing: &str) {
        let Some(name) = Path::new(parsing)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
        else {
            return;
        };
        if let Some((landing, _)) = self.landing.as_mut() {
            landing.names.retain(|n| n.to_lowercase() != name);
            if landing.names.is_empty() {
                self.landing = None;
            }
        }
    }

    /// Items that came to the desktop folders since the last read (renamed, pasted, put back by
    /// Ctrl+Z, saved by another program) and that the shell doesn't list yet: shown at once until
    /// it lists them, in the places of items just gone (`freed`: a renamed item stays where it
    /// was), then in the first free places, as the shell puts them. Not those let go on the
    /// desktop from another program: they wait for the shell, to go where they were let go.
    pub(super) fn show_fresh(&mut self, fresh: Vec<shell_desk::DeskItem>, freed: Vec<(i32, i32)>) {
        if fresh.is_empty() {
            return;
        }
        let landing: Vec<String> = self.landing.as_ref().map_or_else(Vec::new, |(l, _)| {
            l.names.iter().map(|n| n.to_lowercase()).collect()
        });
        let area = self.icon_area(self.main_corner());
        let mut others: Vec<(i32, i32)> = self.layout.items.iter().map(|i| i.at).collect();
        let mut freed = freed.into_iter();
        for mut item in fresh {
            let name = Path::new(&item.parsing)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase());
            let shown = self
                .layout
                .items
                .iter()
                .any(|i| i.parsing.eq_ignore_ascii_case(&item.parsing));
            if shown || name.is_some_and(|n| landing.contains(&n)) {
                continue;
            }
            item.at = freed
                .next()
                .unwrap_or_else(|| super::first_free_place(&others, self.layout.spacing, area));
            others.push(item.at);
            self.layout.items.push(item.clone());
            self.coming.push(Coming { item });
        }
    }

    /// The layout was just read: the items made here that it doesn't list yet go back in it,
    /// while they are still there and for a while; those it lists are the shell's from then on.
    pub(super) fn keep_coming(&mut self) {
        if self.coming.is_empty() {
            return;
        }
        let listed: HashSet<String> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.to_lowercase())
            .collect();
        let went: Vec<String> = self
            .coming
            .iter()
            .filter(|c| !Path::new(&c.item.parsing).exists())
            .map(|c| c.item.parsing.clone())
            .collect();
        for parsing in &went {
            self.forget_landing(parsing);
        }
        self.coming.retain(|c| {
            !listed.contains(&c.item.parsing.to_lowercase()) && !went.contains(&c.item.parsing)
        });
        self.layout
            .items
            .extend(self.coming.iter().map(|c| c.item.clone()));
    }

    /// The item `before` was renamed to `after` (shown as `shown`): one the shell doesn't list yet
    /// shows by its new name, and still goes where it stands once the shell lists it.
    pub(super) fn renamed_coming(&mut self, before: &str, after: &str, shown: &str) {
        let Some(coming) = self
            .coming
            .iter_mut()
            .find(|c| c.item.parsing.eq_ignore_ascii_case(before))
        else {
            return;
        };
        after.clone_into(&mut coming.item.parsing);
        shown.clone_into(&mut coming.item.name);
        // Shown so at once, not at the next read.
        if let Some(item) = self
            .layout
            .items
            .iter_mut()
            .find(|i| i.parsing.eq_ignore_ascii_case(before))
        {
            after.clone_into(&mut item.parsing);
            shown.clone_into(&mut item.name);
        }
        if let Some(icon) = self.icons.remove(before) {
            self.icons.insert(after.to_owned(), icon);
        }
        let file_name = |p: &str| {
            Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        };
        if let (Some((landing, _)), Some(old), Some(new)) =
            (self.landing.as_mut(), file_name(before), file_name(after))
        {
            for name in &mut landing.names {
                if name.eq_ignore_ascii_case(&old) {
                    name.clone_from(&new);
                }
            }
        }
    }

    /// A key while a new item is being made, before its name box opens: held for the box. Whether
    /// it was held.
    pub(super) fn hold_key_for_new(&mut self, keystroke: &gpui::Keystroke) -> bool {
        let Some(keys) = self.new_keys.as_mut() else {
            return false;
        };
        if keys.since.elapsed() >= NEW_WAIT || self.renaming.is_some() {
            self.new_keys = None;
            return false;
        }
        let m = keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return false;
        }
        if keys.enter || keys.cancel {
            return true;
        }
        match keystroke.key.as_str() {
            "enter" => keys.enter = true,
            "escape" => keys.cancel = true,
            "backspace" => {
                keys.text.pop();
            }
            _ => {
                if let Some(typed) = keystroke
                    .key_char
                    .as_deref()
                    .filter(|c| !c.chars().any(char::is_control))
                {
                    keys.text.push_str(typed);
                }
            }
        }
        true
    }

    /// The new item's name box just opened: what was typed meanwhile goes in it (Enter takes it,
    /// Escape leaves the name).
    pub(super) fn type_held_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keys) = self.new_keys.take() else {
            return;
        };
        if keys.cancel {
            self.cancel_rename(window, cx);
            return;
        }
        if let Some(renaming) = &self.renaming
            && !keys.text.is_empty()
        {
            let end = keys.text.len();
            renaming.input.update(cx, |input, cx| {
                input.set_text(keys.text, cx);
                input.select_range(end..end, cx);
            });
        }
        if keys.enter {
            self.commit_rename(window, cx);
        }
    }

    /// The item `name` the desktop is about to get goes to `spot` (its icon's corner) once the
    /// shell lists it (as files let go there do, `Desk::place_landing`, which takes the pointer
    /// over the icon's middle).
    fn land_here(&mut self, name: String, spot: (i32, i32), before: HashSet<String>) {
        // Files let go from another program are still being placed: they keep their landing,
        // and the new item goes where the shell puts it.
        if self.landing.is_some() {
            return;
        }
        let icon = i32::try_from(self.icon_px).unwrap_or(48).max(1);
        self.landing = Some((
            shell_desk::Landing {
                names: vec![name],
                at: (spot.0 + icon / 2, spot.1 + icon / 2),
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
