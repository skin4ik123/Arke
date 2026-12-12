//! Files dragged from other programs (File Explorer, a mail, a browser) onto Arke's desktop.
//!
//! Arke's desktop is a window laid over the shell's icon list, a child of the same view. A drag
//! from another program asks the window under the pointer, Arke's, and then its parents, for a
//! drop target; the shell's own target is on its icon list, a sibling, so nothing took the files.
//! Arke's desktop window takes them itself here and hands every step on to the shell: over an
//! item that takes drops (a folder, the Recycle Bin, a program; the spots the desktop sets with
//! [`set_drop_spots`]) to that item's own drop target, elsewhere to the desktop folder's. The shell
//! does what it always does with them (copy, move, link, open with), and draws the drag's picture.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::{IDropTarget, RegisterDragDrop, RevokeDragDrop};
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};

use super::bar::ScreenRect;
use crate::types::WindowRef;

/// Each desktop window's items that take drops: rectangles in its client pixels, parsing names.
type Spots = HashMap<isize, Vec<(ScreenRect, String)>>;

/// The spots of [`set_drop_spots`], read by the drop targets.
static SPOTS: LazyLock<Mutex<Spots>> = LazyLock::new(Mutex::default);

/// Sets where on the desktop `window` items take drops (folders, the Recycle Bin, programs): their
/// rectangles in the window's client pixels and their parsing names. Elsewhere a drop goes to the
/// desktop folder.
pub fn set_drop_spots(window: WindowRef, spots: Vec<(ScreenRect, String)>) {
    SPOTS.lock().insert(window.raw(), spots);
}

/// Files from another program let go on the empty desktop: where (the desktop window's client
/// pixels, which are the view's) and their names. The shell puts new items in its next free place;
/// the desktop moves them here once they are there ([`take_landing`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landing {
    /// The files' names (the last part of their paths).
    pub names: Vec<String>,
    /// The pointer where they were let go.
    pub at: (i32, i32),
    /// When.
    pub when: std::time::Instant,
    /// How many of its items were placed already (the next goes after them).
    pub placed: usize,
}

/// The last [`Landing`], until the desktop placed its items or a minute went by.
static LANDING: LazyLock<Mutex<Option<Landing>>> = LazyLock::new(Mutex::default);

/// How long a landing waits for its items (a long copy may take a while to start them).
pub const LANDING_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Files let go on the empty desktop lately, taken (the desktop places their items as they come).
pub fn take_landing() -> Option<Landing> {
    LANDING
        .lock()
        .take()
        .filter(|l| l.when.elapsed() < LANDING_WAIT)
}

/// The item of `window` whose spot holds the client point (`x`, `y`).
fn spot_at(window: isize, x: i32, y: i32) -> Option<String> {
    SPOTS
        .lock()
        .get(&window)?
        .iter()
        .find(|((left, top, right, bottom), _)| {
            x >= *left && x < *right && y >= *top && y < *bottom
        })
        .map(|(_, parsing)| parsing.clone())
}

/// Makes Arke's desktop window `window` take drops from other programs, handing them to the shell
/// (instead of GPUI's own target, which Arke's desktop doesn't use). On the window's thread, once
/// it is embedded; again after each embedding. Whether it took.
pub fn take_drops(window: WindowRef) -> bool {
    let hwnd = HWND(window.raw() as *mut core::ffi::c_void);
    // SAFETY: this process's own window, on the thread that registered its target (fails
    // harmlessly when none is registered).
    let _ = unsafe { RevokeDragDrop(hwnd) };
    // SAFETY: plain COM creation of Windows' own component; `None` just means no drag picture.
    let helper: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
    let target: IDropTarget = com::DeskDrop::new(hwnd, helper).into();
    // SAFETY: this process's window, on its thread (OLE is initialized there by GPUI); Windows
    // keeps the target until it is revoked or the window goes.
    match unsafe { RegisterDragDrop(hwnd, &target) } {
        Ok(()) => true,
        Err(err) => {
            log::warn!("desktop: files dragged in from other programs aren't taken: {err}");
            false
        }
    }
}

#[expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    reason = "the COM macro's generated code trips these pedantic lints"
)]
mod com {
    use std::cell::RefCell;

    use windows::Win32::Foundation::{HWND, POINT, POINTL};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::{IDropTargetHelper, SHGetDesktopFolder};
    use windows::core::{Ref, implement};

    /// A drag going on over the desktop: what is dragged, the item it is over, its target.
    struct Drag {
        data: IDataObject,
        over: Option<String>,
        target: Option<IDropTarget>,
    }

    /// The desktop window's drop target, handing each step on to the shell's.
    #[implement(IDropTarget)]
    pub(super) struct DeskDrop {
        window: HWND,
        helper: Option<IDropTargetHelper>,
        state: RefCell<Option<Drag>>,
    }

    impl DeskDrop {
        pub(super) const fn new(window: HWND, helper: Option<IDropTargetHelper>) -> Self {
            Self {
                window,
                helper,
                state: RefCell::new(None),
            }
        }

        /// The item under the screen point `at` that takes drops, if any.
        fn over(&self, at: &POINTL) -> Option<String> {
            let mut point = POINT { x: at.x, y: at.y };
            // SAFETY: this process's window; `point` outlives the call.
            if !unsafe { ScreenToClient(self.window, &raw mut point) }.as_bool() {
                return None;
            }
            super::spot_at(self.window.0 as isize, point.x, point.y)
        }

        /// The shell's drop target for `item` (its parsing name), or the desktop folder's.
        fn target_for(&self, item: Option<&str>) -> Option<IDropTarget> {
            if let Some(parsing) = item {
                let (parent, _id, last) = super::super::in_parent(parsing)?;
                // SAFETY: `last` is the item's id in `parent`, kept alive by `_id` for the call.
                return unsafe { parent.GetUIObjectOf(self.window, &[last], None) }.ok();
            }
            // SAFETY: plain shell call on this thread.
            let desktop = unsafe { SHGetDesktopFolder() }.ok()?;
            // SAFETY: a COM call on the desktop folder; only the drop target is asked for.
            unsafe { desktop.CreateViewObject(self.window) }.ok()
        }

        /// Moves the drag to the item under `at` when it changed: the old target hears it leave,
        /// the new one hears it enter, and `effect` gets the new one's answer. Whether it moved.
        fn follow(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> bool {
            let over = self.over(at);
            {
                let state = self.state.borrow();
                match state.as_ref() {
                    None => return false,
                    Some(drag) if drag.over == over && drag.target.is_some() => return false,
                    Some(_) => {}
                }
            }
            // Out of the cell for the COM calls below: a target that pumps messages while it
            // answers can bring this object's own calls back in meanwhile (no borrow held then).
            let Some(mut drag) = self.state.borrow_mut().take() else {
                return false;
            };
            if let Some(old) = drag.target.take() {
                // SAFETY: a COM call on the target that heard the drag enter.
                let _ = unsafe { old.DragLeave() };
            }
            drag.target = self.target_for(over.as_deref());
            drag.over = over;
            if let Some(target) = &drag.target {
                // SAFETY: a COM call; `effect` is the caller's out value, valid for the call.
                let _ = unsafe { target.DragEnter(&drag.data, keys, *at, effect) };
            } else {
                none(effect);
            }
            // Back, unless a new drag came in meanwhile.
            let mut state = self.state.borrow_mut();
            if state.is_none() {
                *state = Some(drag);
            }
            true
        }

        /// Shows the drag's picture as the shell draws it (`step` given the helper and the point).
        fn picture(&self, at: &POINTL, step: impl FnOnce(&IDropTargetHelper, *const POINT)) {
            if let Some(helper) = &self.helper {
                let point = POINT { x: at.x, y: at.y };
                step(helper, &raw const point);
            }
        }
    }

    /// Nothing would happen here.
    fn none(effect: *mut DROPEFFECT) {
        // SAFETY: `effect` is the out value Windows passed for the call, valid for it.
        unsafe { *effect = DROPEFFECT_NONE };
    }

    /// The effect a target answered.
    fn answer(effect: *mut DROPEFFECT) -> DROPEFFECT {
        // SAFETY: as in `none`.
        unsafe { *effect }
    }

    /// Notes the files of `data` let go at the screen point `at` on the empty desktop of
    /// `window`, for the desktop to move their items there ([`super::Landing`]).
    fn note_landing(window: HWND, data: &IDataObject, at: &POINTL) {
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: a COM call on the dragged data; the medium is released below.
        let Ok(mut medium) = (unsafe { data.GetData(&raw const format) }) else {
            // Not files (text, a picture from a browser): nothing to place.
            return;
        };
        // SAFETY: a CF_HDROP medium holds an HGLOBAL.
        let hdrop = HDROP(unsafe { medium.u.hGlobal }.0);
        // SAFETY: `hdrop` is the medium's, valid until it is released.
        let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
        let names: Vec<String> = (0..count.min(256))
            .filter_map(|i| {
                let mut buffer = vec![0u16; 1024];
                // SAFETY: as above; `buffer` is writable for its length.
                let len = unsafe { DragQueryFileW(hdrop, i, Some(&mut buffer)) } as usize;
                let path = String::from_utf16_lossy(&buffer[..len.min(buffer.len())]);
                std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .collect();
        // SAFETY: releases the medium GetData returned, once.
        unsafe { ReleaseStgMedium(&raw mut medium) };
        let mut point = POINT { x: at.x, y: at.y };
        // SAFETY: this process's window; `point` is writable.
        if names.is_empty() || !unsafe { ScreenToClient(window, &raw mut point) }.as_bool() {
            return;
        }
        *super::LANDING.lock() = Some(super::Landing {
            names,
            at: (point.x, point.y),
            when: std::time::Instant::now(),
            placed: 0,
        });
    }

    impl IDropTarget_Impl for DeskDrop_Impl {
        fn DragEnter(
            &self,
            data: Ref<IDataObject>,
            keys: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            let data = data.ok()?.clone();
            *self.state.borrow_mut() = Some(Drag {
                data: data.clone(),
                over: None,
                target: None,
            });
            // Entered with no target yet: `follow` finds it and passes the entry on.
            self.follow(keys, at, effect);
            let shown = answer(effect);
            self.picture(at, |helper, point| {
                // SAFETY: a COM call with values valid for it.
                let _ = unsafe { helper.DragEnter(self.window, &data, point, shown) };
            });
            Ok(())
        }

        fn DragOver(
            &self,
            keys: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            if !self.follow(keys, at, effect) {
                let target = self.state.borrow().as_ref().and_then(|d| d.target.clone());
                if let Some(target) = target {
                    // SAFETY: a COM call on the target the drag is over; `effect` is the caller's.
                    let _ = unsafe { target.DragOver(keys, *at, effect) };
                } else {
                    none(effect);
                }
            }
            let shown = answer(effect);
            self.picture(at, |helper, point| {
                // SAFETY: a COM call with values valid for it.
                let _ = unsafe { helper.DragOver(point, shown) };
            });
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            let target = self.state.borrow_mut().take().and_then(|d| d.target);
            if let Some(target) = target {
                // SAFETY: a COM call on the target that heard the drag enter.
                let _ = unsafe { target.DragLeave() };
            }
            if let Some(helper) = &self.helper {
                // SAFETY: plain COM call.
                let _ = unsafe { helper.DragLeave() };
            }
            Ok(())
        }

        fn Drop(
            &self,
            data: Ref<IDataObject>,
            keys: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            let data = data.ok()?.clone();
            // Dropped somewhere else than it last was over: that item's target takes it.
            self.follow(keys, at, effect);
            let on_empty = self.over(at).is_none();
            let target = self.state.borrow_mut().take().and_then(|d| d.target);
            if let Some(target) = target {
                // SAFETY: a COM call on the target the drag is over; `effect` is the caller's.
                let _ = unsafe { target.Drop(&data, keys, *at, effect) };
            } else {
                none(effect);
            }
            let shown = answer(effect);
            // Taken by the desktop folder (not refused, nor cancelled at its question): its items
            // are to stand where they were let go.
            if on_empty && shown != DROPEFFECT_NONE {
                note_landing(self.window, &data, at);
            }
            self.picture(at, |helper, point| {
                // SAFETY: a COM call with values valid for it.
                let _ = unsafe { helper.Drop(&data, point, shown) };
            });
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_goes_to_the_item_under_it_or_to_the_desktop() {
        let window = WindowRef::from_raw(0x51);
        set_drop_spots(
            window,
            vec![
                ((10, 10, 90, 100), r"C:\Users\me\Desktop\Docs".to_owned()),
                (
                    (100, 10, 180, 100),
                    "::{645FF040-5081-101B-9F08-00AA002F954E}".to_owned(),
                ),
            ],
        );
        assert_eq!(
            spot_at(0x51, 50, 50).as_deref(),
            Some(r"C:\Users\me\Desktop\Docs")
        );
        assert_eq!(
            spot_at(0x51, 120, 20).as_deref(),
            Some("::{645FF040-5081-101B-9F08-00AA002F954E}")
        );
        assert_eq!(
            spot_at(0x51, 95, 50),
            None,
            "between the items: the desktop"
        );
        assert_eq!(spot_at(0x52, 50, 50), None, "another window's spots");
    }
}
