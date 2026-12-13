//! Dragging on the desktop, as on the shell's: icons dragged over the empty desktop stand where
//! they are let go (on the shell's grid when its "Align icons to grid" is on, never past the work
//! area; the shell's own view keeps the places, its auto arrange included);
//! let go on a folder they move into it, on the Recycle Bin they are deleted to it, on a program
//! they are opened with it. Over another program's window the drag is handed to Windows drag and
//! drop, so the files can go into any program.
//!
//! Files dragged in from other programs aren't Arke's to take: Arke's desktop isn't a drop target
//! (`platform::desk::embed` revokes it), so Windows hands them to the shell's desktop view right
//! under it, which takes them as it always does (Outlook attachments, archivers' own drops, the
//! right-drag menu, folders and the Recycle Bin under the pointer, the place they land), and the
//! desktop reads the change.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    Context, DragMoveEvent, Pixels, Point, Render, RenderImage, Window, div, img, prelude::*, px,
};

use super::Desk;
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
                        img(Arc::clone(icon))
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
        // Over the desktop (Arke's window is a child of the shell's) the drag stays the desktop's.
        if self.handed_out || shell_desk::desktop_at_cursor() {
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
        let moved: Vec<(i32, i32)> = self
            .layout
            .items
            .iter()
            .filter(|i| dragged.names.contains(&i.parsing))
            .map(|i| i.at)
            .collect();
        let (dx, dy) = self.keep_group_inside(&moved, (dx, dy));
        let places: Vec<(String, (i32, i32))> = self
            .layout
            .items
            .iter()
            .filter(|i| dragged.names.contains(&i.parsing))
            .map(|i| (i.parsing.clone(), (i.at.0 + dx, i.at.1 + dy)))
            .collect();
        let places = self.on_grid(places);
        // Drawn there at once; the shell's places come with the next read.
        for item in &mut self.layout.items {
            if let Some((_, at)) = places.iter().find(|(n, _)| *n == item.parsing) {
                item.at = *at;
            }
        }
        cx.notify();
        crate::desk::note_moved_by_hand();
        let stored = cx
            .background_executor()
            .spawn(async move { shell_desk::place_items(&places) });
        cx.spawn(async move |this, cx| {
            stored.await;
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
        copy: bool,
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
        self.files_onto(paths, target, kind, copy, cx);
    }

    /// `paths` onto item `target`: moved into a folder (copied with Ctrl), deleted to the Recycle
    /// Bin, or opened with a program. Off the UI thread; the desktop is read again after.
    fn files_onto(
        &self,
        paths: Vec<PathBuf>,
        target: &str,
        kind: ItemKind,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let target = PathBuf::from(target);
        let done = cx.background_executor().spawn(async move {
            let op = match (kind, copy) {
                (ItemKind::RecycleBin, _) => FileOp::Delete {
                    paths,
                    recycle: true,
                },
                (ItemKind::Program, _) => {
                    shell_desk::open_with_files(&target, &paths);
                    return None;
                }
                (_, true) => FileOp::Copy {
                    sources: paths,
                    dest: target,
                },
                _ => FileOp::Move {
                    sources: paths,
                    dest: target,
                },
            };
            shell.file_op_undoable(&op, owner).1.map(|undo| (op, undo))
        });
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |this, cx| {
                if let Some((op, undo)) = done {
                    this.note_done(op, Some(undo));
                }
                this.reload(cx);
            });
        })
        .detach();
    }
}
