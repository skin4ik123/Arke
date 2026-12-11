//! Dragging on the desktop, as on the shell's: icons dragged over the empty desktop stand where
//! they are let go (the shell's own view keeps the places, its grid and auto arrange included);
//! let go on a folder they move into it, on the Recycle Bin they are deleted to it, on a program
//! they are opened with it. Over another program's window the drag is handed to Windows drag and
//! drop, so the files can go into any program. Files dragged in from other programs come to the
//! desktop where they are let go: moved from the same drive, copied from another (Ctrl copies,
//! Shift moves, Alt makes shortcuts), as File Explorer does.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    Context, DragMoveEvent, ExternalPaths, Pixels, Point, Render, RenderImage, Window, div, img,
    prelude::*, px,
};

use super::Desk;
use crate::platform::DropEffect;
use crate::platform::desk::{self as shell_desk, ItemKind};
use crate::shell::{DragOffers, DragOutEnd, FileOp};
use crate::theme;

/// The items a drag on the desktop carries.
#[derive(Clone)]
pub(super) struct DraggedDesk {
    /// Their parsing names, in the view's order.
    pub(super) names: Vec<String>,
    /// The icons drawn under the pointer (a few at most).
    icons: Vec<Arc<RenderImage>>,
}

/// What follows the pointer while desktop items are dragged: their icons stacked, and how many
/// there are.
pub(super) struct DragPreview {
    icons: Vec<Arc<RenderImage>>,
    count: usize,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let side = px(48.);
        div()
            .relative()
            .size(side + px(12.))
            .opacity(0.8)
            .children(
                self.icons
                    .iter()
                    .take(3)
                    .enumerate()
                    .rev()
                    .map(|(ix, icon)| {
                        let shift = px(4. * ix as f32);
                        img(icon.clone())
                            .absolute()
                            .left(shift)
                            .top(shift)
                            .size(side)
                    }),
            )
            .when(self.count > 1, |d| {
                d.child(
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .px(theme::s_6())
                        .rounded(theme::r_8())
                        .bg(theme::signal())
                        .text_color(theme::on_signal())
                        .text_size(theme::fs_12())
                        .child(self.count.to_string()),
                )
            })
    }
}

/// What a drop of files from another program does on the desktop, by the keys held and whether
/// they come from the drive the desktop is on, as File Explorer decides.
pub(super) fn external_effect(
    control: bool,
    shift: bool,
    alt: bool,
    same_drive: bool,
) -> DropEffect {
    match (control, shift, alt) {
        (_, _, true) | (true, true, _) => DropEffect::Link,
        (true, false, _) => DropEffect::Copy,
        (false, true, _) => DropEffect::Move,
        (false, false, _) if same_drive => DropEffect::Move,
        (false, false, _) => DropEffect::Copy,
    }
}

/// Whether `a` and `b` are on the same drive (or share).
fn same_drive(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| {
        p.components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
    };
    root(a).is_some() && root(a) == root(b)
}

impl Desk {
    /// The drag an item starts: the selection when it is selected, else the item alone.
    pub(super) fn drag_of(&self, name: &str) -> DraggedDesk {
        let names: Vec<String> = if self.pick.is_selected(name) {
            let order: Vec<&str> = self
                .layout
                .items
                .iter()
                .map(|i| i.parsing.as_str())
                .collect();
            self.pick
                .in_order(&order)
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            vec![name.to_owned()]
        };
        let icons = names
            .iter()
            .filter_map(|n| self.icons.get(n).cloned())
            .take(3)
            .collect();
        DraggedDesk { names, icons }
    }

    /// What follows the pointer for `dragged`.
    pub(super) fn drag_preview(dragged: &DraggedDesk) -> DragPreview {
        DragPreview {
            icons: dragged.icons.clone(),
            count: dragged.names.len(),
        }
    }

    /// The desktop's items moved under the pointer: a press no longer selects on release, and
    /// over another program's window the drag goes to Windows drag and drop.
    pub(super) fn dragging(
        &mut self,
        event: &DragMoveEvent<DraggedDesk>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_selects = None;
        if self.handed_out || !self.shell.covered_at_cursor(self.me) {
            return;
        }
        let paths: Vec<PathBuf> = event
            .drag(cx)
            .names
            .iter()
            .filter(|n| !n.starts_with("::"))
            .map(PathBuf::from)
            .collect();
        if paths.is_empty() {
            return;
        }
        self.handed_out = true;
        let shell = Arc::clone(&self.shell);
        let handle = window.window_handle();
        let this = cx.weak_entity();
        // The Windows drag loop starts after this event is handled, outside GPUI's dispatch.
        cx.spawn(async move |_, cx| {
            let end = shell.drag_out(&paths, DragOffers::ALL, None, false);
            if let Err(err) = &end {
                log::warn!("desktop: drag to another program failed: {err}");
            }
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, _| this.handed_out = false);
                // Back over the desktop: its own drag goes on; otherwise it is over.
                if !matches!(end, Ok(DragOutEnd::Returned)) {
                    cx.stop_active_drag(window);
                }
                window.refresh();
            });
        })
        .detach();
    }

    /// Desktop items let go on the empty desktop at `at`: they stand there, kept apart as they
    /// were.
    pub(super) fn drop_on_empty(
        &mut self,
        dragged: &DraggedDesk,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.press_at.take() else {
            return;
        };
        let scale = self.scale.max(0.5);
        let dx = (f32::from(at.x - from.x) * scale).round() as i32;
        let dy = (f32::from(at.y - from.y) * scale).round() as i32;
        if dx == 0 && dy == 0 {
            return;
        }
        let places: Vec<(String, (i32, i32))> = self
            .layout
            .items
            .iter()
            .filter(|i| dragged.names.contains(&i.parsing))
            .map(|i| (i.parsing.clone(), (i.at.0 + dx, i.at.1 + dy)))
            .collect();
        // Drawn there at once; the shell's places (snapped to its grid) come with the next read.
        for item in &mut self.layout.items {
            if let Some((_, at)) = places.iter().find(|(n, _)| *n == item.parsing) {
                item.at = *at;
            }
        }
        cx.notify();
        let placed = cx
            .background_executor()
            .spawn(async move { shell_desk::place_items(&places) });
        cx.spawn(async move |this, cx| {
            placed.await;
            let _ = this.update(cx, Self::reload);
        })
        .detach();
    }

    /// Desktop items let go on item `target` (`kind`): into a folder, to the Recycle Bin, opened
    /// with a program. Let go on one of themselves, or on another kind of item, they move as on the
    /// empty desktop.
    pub(super) fn drop_on_item(
        &mut self,
        dragged: &DraggedDesk,
        target: &str,
        kind: ItemKind,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if dragged.names.iter().any(|n| n == target) || kind == ItemKind::Other {
            self.drop_on_empty(dragged, at, cx);
            return;
        }
        self.press_at = None;
        let paths: Vec<PathBuf> = dragged
            .names
            .iter()
            .filter(|n| !n.starts_with("::"))
            .map(PathBuf::from)
            .collect();
        self.files_onto(paths, target, kind, DropEffect::Move, cx);
    }

    /// Files dragged in from another program, let go at `at` (on item `target` of `kind`, or the
    /// empty desktop).
    pub(super) fn drop_external(
        &mut self,
        paths: &ExternalPaths,
        target: Option<(&str, ItemKind)>,
        at: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let paths = paths.paths().to_vec();
        let m = window.modifiers();
        match target {
            Some((target, kind)) if kind != ItemKind::Other => {
                let effect = match kind {
                    ItemKind::RecycleBin => DropEffect::Move,
                    _ => self.effect_for(&paths, &m),
                };
                self.files_onto(paths, target, kind, effect, cx);
            }
            _ => {
                let effect = self.effect_for(&paths, &m);
                self.files_to_desktop(paths, effect, at, cx);
            }
        }
    }

    /// The effect a drop of `paths` from another program would have here, shown by the cursor
    /// while they are dragged over the desktop.
    pub(super) fn drag_over_external(
        &self,
        event: &DragMoveEvent<ExternalPaths>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let paths = event.drag(cx).paths();
        let effect = self.effect_for(paths, &window.modifiers());
        let allowed = crate::platform::sys::drop_allows(effect);
        crate::platform::sys::show_drop_effect(allowed.then_some(effect));
    }

    fn effect_for(&self, paths: &[PathBuf], m: &gpui::Modifiers) -> DropEffect {
        let desktop = shell_desk::desktop_folder().unwrap_or_default();
        let same = paths.first().is_some_and(|p| same_drive(p, &desktop));
        external_effect(m.control, m.shift, m.alt, same)
    }

    /// `paths` onto item `target`: moved or copied into a folder, deleted to the Recycle Bin, or
    /// opened with a program. Off the UI thread; the desktop is read again after.
    fn files_onto(
        &self,
        paths: Vec<PathBuf>,
        target: &str,
        kind: ItemKind,
        effect: DropEffect,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let target = PathBuf::from(target);
        let done = cx.background_executor().spawn(async move {
            let op = match (kind, effect) {
                (ItemKind::RecycleBin, _) => FileOp::Delete {
                    paths,
                    recycle: true,
                },
                (ItemKind::Program, _) => {
                    return shell_desk::open_with_files(&target, &paths);
                }
                (_, DropEffect::Copy) => FileOp::Copy {
                    sources: paths,
                    dest: target,
                },
                _ => FileOp::Move {
                    sources: paths,
                    dest: target,
                },
            };
            shell.file_op(&op, owner).is_ok()
        });
        cx.spawn(async move |this, cx| {
            done.await;
            let _ = this.update(cx, Self::reload);
        })
        .detach();
    }

    /// Files from another program onto the empty desktop at `at`: copied, moved, or shortcuts
    /// made, into the user's desktop folder; then they stand where they were let go.
    fn files_to_desktop(
        &self,
        paths: Vec<PathBuf>,
        effect: DropEffect,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(desktop) = shell_desk::desktop_folder() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let scale = self.scale.max(0.5);
        let cell = (self.layout.spacing.0.max(1), self.layout.spacing.1.max(1));
        let first = (
            (f32::from(at.x) * scale).round() as i32,
            (f32::from(at.y) * scale).round() as i32,
        );
        let landed: Vec<String> = paths
            .iter()
            .filter_map(|p| p.file_name())
            .map(|name| {
                let mut target = desktop.join(name);
                if effect == DropEffect::Link {
                    target.set_extension("lnk");
                }
                target.to_string_lossy().into_owned()
            })
            .collect();
        let done = cx.background_executor().spawn(async move {
            let ok = match effect {
                DropEffect::Link => shell_desk::make_shortcuts(&paths, &desktop),
                DropEffect::Copy => shell
                    .file_op(
                        &FileOp::Copy {
                            sources: paths,
                            dest: desktop,
                        },
                        owner,
                    )
                    .is_ok(),
                DropEffect::Move => shell
                    .file_op(
                        &FileOp::Move {
                            sources: paths,
                            dest: desktop,
                        },
                        owner,
                    )
                    .is_ok(),
            };
            if ok {
                // One under another from where they were let go, as a drop of many lands.
                let places: Vec<(String, (i32, i32))> = landed
                    .into_iter()
                    .enumerate()
                    .map(|(ix, name)| {
                        let row = i32::try_from(ix).unwrap_or(0);
                        (name, (first.0, first.1 + row * cell.1))
                    })
                    .collect();
                // The shell learns of the new files first.
                std::thread::sleep(std::time::Duration::from_millis(300));
                shell_desk::place_items(&places);
            }
            ok
        });
        cx.spawn(async move |this, cx| {
            done.await;
            let _ = this.update(cx, Self::reload);
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_from_another_program_does_what_file_explorer_does() {
        assert_eq!(external_effect(false, false, false, true), DropEffect::Move);
        assert_eq!(
            external_effect(false, false, false, false),
            DropEffect::Copy
        );
        assert_eq!(external_effect(true, false, false, true), DropEffect::Copy);
        assert_eq!(external_effect(false, true, false, false), DropEffect::Move);
        assert_eq!(external_effect(true, true, false, true), DropEffect::Link);
        assert_eq!(external_effect(false, false, true, true), DropEffect::Link);
    }

    #[test]
    fn drives_compare_by_their_root() {
        assert!(same_drive(Path::new(r"C:\a\b"), Path::new(r"c:\Users\d")));
        assert!(!same_drive(Path::new(r"D:\a"), Path::new(r"C:\Users\d")));
    }
}
