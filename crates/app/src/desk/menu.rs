//! The desktop's context menus, drawn as Windows 11 draws its own (rounded, a row of labelled
//! icon buttons on top), with everything Windows has in them: Windows' own menu for the items or
//! the desktop's empty space, read out of process with the extensions (`Shell::shell_menu`), laid
//! out in the menu itself instead of under "Show more options". The empty space's menu adds what
//! the shell's desktop view has (View, Sort by, Refresh), Display settings and Personalize.
//!
//! Each level is a popup window of its own (`crate::popup`), as in the file list's menus; a
//! submenu opens beside its row. The keys stay with the desktop's window.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnimationExt as _, AnyElement, AnyWindowHandle, App, Bounds, Context, ElementId, Pixels,
    RenderImage, SharedString, Task, WeakEntity, Window, canvas, div, img, prelude::*, px,
};
use rust_i18n::t;

use super::Desk;
use crate::assets::Icon;
use crate::components::menu_row::MenuRow;
use crate::platform::desk::{self as shell_desk, SortBy, ViewSwitch};
use crate::shell::{ShellMenu, ShellMenuEntry};
use crate::theme::{self, UiFont as _};

/// A button of the menu's strip (Cut, Copy, Rename...), in logical pixels.
const STRIP_BUTTON_W: f32 = 64.;

/// The next menu's number.
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// How long the pointer rests on a submenu's row before it opens (Windows' default).
const SUBMENU_DELAY: Duration = Duration::from_millis(400);

/// Each drawn row's bounds in its level's window, by (level, row).
type Geometry = Rc<RefCell<HashMap<(usize, usize), Bounds<Pixels>>>>;

/// What a menu is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// The selected items (parsing names).
    Items(Vec<String>),
    /// The desktop's empty space.
    Empty,
}

/// What a row does.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Act {
    /// An entry of Windows' menu, by its number in the menu's session.
    Windows(u32),
    /// Rename the item (in place, on the desktop).
    Rename,
    /// Open the items (before Windows' menu came).
    Open,
    /// Windows' Properties of the items.
    Properties,
    /// View › icon size.
    IconSize(i32),
    /// View › a switch, to be set to the value.
    Switch(ViewSwitch, bool),
    /// Sort by, up or not.
    Sort(SortBy, bool),
    /// Read the desktop again.
    Refresh,
    /// Open a Settings page.
    Settings(&'static str),
    /// New › Folder, put down where the menu was opened.
    NewFolder,
    /// New › this file type (`desk/create.rs`).
    NewFile(crate::shell::NewType),
    /// New › Text document, before the types were read or when none is registered for `.txt`.
    NewText,
    /// New › Shortcut (Windows' wizard names it).
    NewShortcut,
    /// Undo the desktop's last operation (Ctrl+Z).
    Undo,
    /// The items on the clipboard to be moved (Ctrl+X).
    Cut,
    /// The items on the clipboard to be copied (Ctrl+C).
    Copy,
    /// The items to the Recycle Bin (Delete).
    Delete,
    /// Paste the clipboard's files here (Ctrl+V).
    Paste,
    /// Windows' "Open with" dialog for the file.
    ChooseApp,
    /// The items' paths on the clipboard, each in quotes, as Windows' "Copy as path".
    CopyPath,
    /// Empty the Recycle Bin (Windows asks first).
    EmptyBin,
    /// Compress the items or extract the archive, in Prostor's explorer (`Request::Archive`).
    Archive(crate::instance::ArchiveAct),
    /// A row that does nothing (Windows' entries still being read).
    Nothing,
}

/// A row's mark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mark {
    #[default]
    None,
    Check,
    Dot,
}

/// A row of a level.
#[derive(Clone)]
pub(super) enum Row {
    Line,
    Item {
        label: SharedString,
        glyph: Option<Icon>,
        image: Option<Arc<RenderImage>>,
        shortcut: Option<SharedString>,
        bold: bool,
        mark: Mark,
        enabled: bool,
        act: Act,
    },
    Sub {
        label: SharedString,
        glyph: Option<Icon>,
        image: Option<Arc<RenderImage>>,
        enabled: bool,
        rows: Vec<Self>,
        /// Windows fills it only when it opens (`Shell::fill_shell_submenu`).
        lazy: Option<u32>,
    },
}

impl Row {
    fn item(label: SharedString, glyph: Icon, act: Act) -> Self {
        Self::Item {
            label,
            glyph: Some(glyph),
            image: None,
            shortcut: None,
            bold: false,
            mark: Mark::None,
            enabled: true,
            act,
        }
    }

    fn marked(label: SharedString, mark: Mark, act: Act) -> Self {
        Self::Item {
            label,
            glyph: None,
            image: None,
            shortcut: None,
            bold: false,
            mark,
            enabled: true,
            act,
        }
    }

    fn with_shortcut(mut self, keys: &'static str) -> Self {
        if let Self::Item { shortcut, .. } = &mut self {
            *shortcut = Some(keys.into());
        }
        self
    }

    const fn is_line(&self) -> bool {
        matches!(self, Self::Line)
    }

    fn enabled(&self) -> bool {
        match self {
            Self::Line => false,
            Self::Item { enabled, .. } | Self::Sub { enabled, .. } => *enabled,
        }
    }
}

/// The row of icon buttons on top of an items' menu: cut, copy, rename, share, delete.
#[derive(Clone, Debug, Default)]
pub(super) struct Strip {
    cut: Option<Act>,
    copy: Option<Act>,
    rename: Option<Act>,
    share: Option<Act>,
    delete: Option<Act>,
}

impl Strip {
    fn buttons(&self) -> [(Icon, SharedString, Option<Act>); 5] {
        [
            (Icon::Cut, t!("menu.cut").into(), self.cut.clone()),
            (Icon::Copy, t!("menu.copy").into(), self.copy.clone()),
            (Icon::Rename, t!("menu.rename").into(), self.rename.clone()),
            (Icon::Share, t!("desk.share").into(), self.share.clone()),
            (Icon::Trash, t!("menu.delete").into(), self.delete.clone()),
        ]
    }
}

/// An open level's window.
struct LevelPopup {
    path: Vec<usize>,
    state: Rc<crate::popup::PopupState>,
}

/// An open context menu.
pub(super) struct Menu {
    serial: u64,
    pub(super) target: Target,
    /// Where it opens, in physical screen pixels.
    at: (i32, i32),
    /// Where the right-click was, in this window's physical pixels (some commands open there).
    client_at: (i32, i32),
    owner: AnyWindowHandle,
    strip: Option<Strip>,
    rows: Vec<Row>,
    /// The open submenus: the row at each level.
    open: Vec<usize>,
    /// The row lit at each level.
    lit: Vec<Option<usize>>,
    popups: Vec<LevelPopup>,
    opening: bool,
    failed: bool,
    group: crate::popup::Group,
    /// Each drawn row's bounds in its level's window: (level, row).
    geometry: Geometry,
    /// Windows' menu, once read: invoked by its session, released if nothing is chosen.
    session: Option<u64>,
    /// A submenu about to open under the pointer.
    pending: Option<Task<()>>,
    /// The pointer has moved since the menu opened: a row the menu opened under lights only
    /// then, as in the file list's menus.
    pointer_moved: bool,
    /// While Windows' entries are read: the menu isn't shown yet, so it appears once, whole,
    /// rather than first without them and then again with them. Ends it after [`WHOLE_WAIT`].
    /// Only the whole classic menu (Shift) waits.
    waiting: Option<Task<()>>,
    /// The row of "Show more options" (Windows' and the programs' entries, read meanwhile);
    /// `None` in the classic menu, which has them all in it.
    more: Option<usize>,
}

/// The longest a menu waits for Windows' entries before it is shown without them.
const WHOLE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

impl Menu {
    /// Level `level` was filled while open (Windows' rows came): opened from the keys (the
    /// pointer hasn't moved since the menu opened), its first row is lit, as on opening it.
    fn light_first_after_fill(&mut self, level: usize) {
        if self.pointer_moved || self.open.len() < level {
            return;
        }
        let first = self.level(level).iter().position(Row::enabled);
        if let Some(slot) = self.lit.get_mut(level)
            && slot.is_none()
        {
            *slot = first;
        }
    }

    /// Windows' menu couldn't be read (or there was nothing to read it for): shown as it is, and
    /// "Show more options" says there is nothing more rather than loading on.
    fn nothing_from_windows(&mut self) {
        self.waiting = None;
        if let Some(Row::Sub { rows, .. }) = self.more.and_then(|at| self.rows.get_mut(at)) {
            *rows = vec![nothing_row()];
        }
    }

    /// The rows of the level at `level` (0: the menu itself).
    fn level(&self, level: usize) -> &[Row] {
        let mut rows = self.rows.as_slice();
        for &ix in self.open.iter().take(level) {
            match rows.get(ix) {
                Some(Row::Sub { rows: sub, .. }) => rows = sub,
                _ => return &[],
            }
        }
        rows
    }

    fn level_mut(&mut self, level: usize) -> Option<&mut Vec<Row>> {
        let mut rows = &mut self.rows;
        for &ix in self.open.iter().take(level) {
            match rows.get_mut(ix) {
                Some(Row::Sub { rows: sub, .. }) => rows = sub,
                _ => return None,
            }
        }
        Some(rows)
    }
}

impl Desk {
    /// Opens the menu for `target` at `position` (this window, logical pixels): the rows it can
    /// show at once, then Windows' own when they are read.
    pub(super) fn open_menu(
        &mut self,
        target: Target,
        position: gpui::Point<Pixels>,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(cx);
        let scale = window.scale_factor();
        let at = crate::popup::to_screen(window, position);
        let client_at = (
            (f32::from(position.x) * scale).round() as i32,
            (f32::from(position.y) * scale).round() as i32,
        );
        // As in Windows 11: the desktop's own commands at once, Windows' and the programs'
        // under "Show more options" (read meanwhile); with Shift the classic menu, all of it,
        // shown once it is read.
        let classic = extended;
        let (strip, mut rows) = match &target {
            Target::Items(names) => (Some(Self::own_strip(names)), self.own_item_rows(names)),
            Target::Empty => {
                self.read_new_types(cx);
                (None, self.empty_rows(&[], !classic))
            }
        };
        let more = (!classic).then(|| {
            rows.push(Row::Line);
            rows.push(more_options(vec![loading_row()]));
            rows.len() - 1
        });
        self.menu = Some(Menu {
            serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            target: target.clone(),
            at,
            client_at,
            owner: window.window_handle(),
            strip,
            rows,
            open: Vec::new(),
            lit: vec![None],
            popups: Vec::new(),
            opening: false,
            failed: false,
            group: crate::popup::Group::default(),
            geometry: Rc::default(),
            session: None,
            pending: None,
            pointer_moved: false,
            waiting: None,
            more,
        });
        // The classic menu: shown without Windows' entries if they take too long.
        if classic {
            let timer = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(WHOLE_WAIT).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(menu) = this.menu.as_mut() {
                        menu.waiting = None;
                        cx.notify();
                    }
                });
            });
            if let Some(menu) = self.menu.as_mut() {
                menu.waiting = Some(timer);
            }
        }
        self.read_windows_menu(target, extended, cx);
        cx.notify();
    }

    /// Reads Windows' menu for `target` off the UI thread and lays it into the open menu.
    fn read_windows_menu(&mut self, target: Target, extended: bool, cx: &mut Context<Self>) {
        let Some(serial) = self.menu.as_ref().map(|m| m.serial) else {
            return;
        };
        let shell = Arc::clone(&self.shell);
        let (paths, background): (Vec<PathBuf>, bool) = match &target {
            Target::Items(names) => (names.iter().map(PathBuf::from).collect(), false),
            Target::Empty => (shell_desk::desktop_folder().into_iter().collect(), true),
        };
        if paths.is_empty() {
            // Nothing to ask Windows for: the menu as it is, now.
            if let Some(menu) = self.menu.as_mut() {
                menu.nothing_from_windows();
            }
            return;
        }
        let read = cx
            .background_executor()
            .spawn(async move { shell.shell_menu(&paths, background, extended).ok() });
        cx.spawn(async move |this, cx| {
            let menu = read.await;
            let _ = this.update(cx, |this, cx| this.lay_in_windows_menu(serial, menu, cx));
        })
        .detach();
    }

    /// Windows' menu came: its entries go into the menu (the open menu `serial` only; a menu
    /// closed meanwhile releases it).
    fn lay_in_windows_menu(
        &mut self,
        serial: u64,
        read: Option<ShellMenu>,
        cx: &mut Context<Self>,
    ) {
        let Some(read) = read else {
            // Nothing from Windows: the menu as it is.
            if let Some(menu) = self.menu.as_mut().filter(|m| m.serial == serial) {
                menu.nothing_from_windows();
                cx.notify();
            }
            return;
        };
        let Some((items, more)) = self
            .menu
            .as_ref()
            .filter(|m| m.serial == serial)
            .map(|m| (matches!(m.target, Target::Items(_)), m.more))
        else {
            self.shell.release_shell_menu(read.session);
            return;
        };
        // Rename only where Windows' own menu offers it (not for This PC's items, say).
        let mut strip = Strip::default();
        let mut properties = None;
        // On the empty space the desktop's own New replaces Windows' (its new item is put down
        // where the menu opened and renamed here).
        let entries: Vec<ShellMenuEntry> = if items {
            read.entries
        } else {
            read.entries
                .into_iter()
                .filter(|e| !is_windows_new(e))
                .collect()
        };
        // Under "Show more options": all of Windows' menu as it is.
        if let Some(at) = more {
            let all = windows_rows(&entries, false, &mut Strip::default(), &mut None);
            if let Some(menu) = self.menu.as_mut() {
                menu.waiting = None;
                menu.session = Some(read.session);
                if let Some(Row::Sub { rows, .. }) = menu.rows.get_mut(at) {
                    *rows = if all.is_empty() {
                        vec![nothing_row()]
                    } else {
                        all
                    };
                }
                if menu.open.first() == Some(&at) {
                    menu.light_first_after_fill(1);
                }
            }
            cx.notify();
            return;
        }
        let windows = windows_rows(&entries, true, &mut strip, &mut properties);
        let rows = if items {
            let mut rows = windows;
            if let Some(properties) = properties {
                rows.push(Row::Line);
                rows.push(properties);
            }
            tidy(rows)
        } else {
            self.empty_rows(&windows, false)
        };
        if let Some(menu) = self.menu.as_mut() {
            menu.waiting = None;
            menu.session = Some(read.session);
            menu.rows = rows;
            if items {
                menu.strip = Some(strip);
            }
            menu.open.clear();
            menu.lit = vec![None];
        }
        cx.notify();
    }

    /// The empty space's rows: View, Sort by, Refresh, then Windows' entries (`windows`: Paste,
    /// New, the extensions' commands), then Display settings and Personalize.
    /// View: the icon sizes and the layout switches, the current ones marked.
    fn view_row(&self) -> Row {
        let state = self.view_state.unwrap_or_default();
        let size = |label: SharedString, px: i32| {
            Row::marked(
                label,
                if state.icon_size == px {
                    Mark::Dot
                } else {
                    Mark::None
                },
                Act::IconSize(px),
            )
        };
        let switch = |label: SharedString, on: bool, switch: ViewSwitch| {
            Row::marked(
                label,
                if on { Mark::Check } else { Mark::None },
                Act::Switch(switch, !on),
            )
        };
        Row::Sub {
            label: t!("menu.view").into(),
            glyph: Some(Icon::ViewGrid),
            image: None,
            enabled: true,
            rows: vec![
                size(t!("desk.icons_large").into(), 96),
                size(t!("desk.icons_medium").into(), 48),
                size(t!("desk.icons_small").into(), 32),
                Row::Line,
                switch(
                    t!("desk.auto_arrange").into(),
                    state.auto_arrange,
                    ViewSwitch::AutoArrange,
                ),
                switch(
                    t!("desk.align_to_grid").into(),
                    state.align_to_grid,
                    ViewSwitch::AlignToGrid,
                ),
                Row::Line,
                switch(
                    t!("desk.show_icons").into(),
                    state.show_icons,
                    ViewSwitch::ShowIcons,
                ),
            ],
            lazy: None,
        }
    }

    /// Sort by: the shell's columns, the current one marked.
    fn sort_row(&self) -> Row {
        let state = self.view_state.unwrap_or_default();
        let by = |label: SharedString, by: SortBy| {
            let current = state.sort.filter(|(s, _)| *s == by);
            Row::marked(
                label,
                if current.is_some() {
                    Mark::Dot
                } else {
                    Mark::None
                },
                // Again on the same column turns the order around, as in the shell.
                Act::Sort(by, current.is_none_or(|(_, up)| !up)),
            )
        };
        Row::Sub {
            label: t!("desk.sort_by").into(),
            glyph: Some(Icon::Sort),
            image: None,
            enabled: true,
            rows: vec![
                by(t!("desk.sort_name").into(), SortBy::Name),
                by(t!("desk.sort_size").into(), SortBy::Size),
                by(t!("desk.sort_type").into(), SortBy::Type),
                by(t!("desk.sort_modified").into(), SortBy::Modified),
            ],
            lazy: None,
        }
    }

    fn empty_rows(&self, windows: &[Row], own_paste: bool) -> Vec<Row> {
        let mut rows = vec![
            self.view_row(),
            self.sort_row(),
            Row::item(t!("menu.refresh").into(), Icon::Refresh, Act::Refresh).with_shortcut("F5"),
            Row::Line,
        ];
        // Windows' Paste is among its entries in the classic menu; here the desktop's own.
        if own_paste && self.shell.clipboard_has_files() {
            rows.push(
                Row::item(t!("menu.paste").into(), Icon::Paste, Act::Paste).with_shortcut("Ctrl+V"),
            );
        }
        if self.history.can_undo() {
            rows.push(
                Row::item(t!("menu.undo").into(), Icon::Undo, Act::Undo).with_shortcut("Ctrl+Z"),
            );
        }
        rows.extend(windows.iter().cloned());
        rows.push(Row::Line);
        rows.push(self.new_rows());
        rows.push(Row::Line);
        rows.push(Row::item(
            t!("desk.display_settings").into(),
            Icon::Monitor,
            Act::Settings("ms-settings:display"),
        ));
        rows.push(Row::item(
            t!("desk.personalize").into(),
            Icon::Theme,
            Act::Settings("ms-settings:personalization"),
        ));
        tidy(rows)
    }

    /// The icon buttons of the items' menu, the desktop's own: cut, copy and delete for files,
    /// rename for any item (Windows' Share is under "Show more options").
    fn own_strip(names: &[String]) -> Strip {
        let files = !names.is_empty() && names.iter().all(|n| !n.starts_with("::"));
        Strip {
            cut: files.then_some(Act::Cut),
            copy: files.then_some(Act::Copy),
            rename: (!names.is_empty()).then_some(Act::Rename),
            share: None,
            delete: files.then_some(Act::Delete),
        }
    }

    /// The items' menu, the desktop's own rows: Open, Open with (one file), Empty Recycle Bin
    /// (the bin), Copy as path (files), Properties.
    fn own_item_rows(&self, names: &[String]) -> Vec<Row> {
        let files = !names.is_empty() && names.iter().all(|n| !n.starts_with("::"));
        let one = (names.len() == 1).then(|| names[0].as_str());
        let kind = one.and_then(|n| {
            self.layout
                .items
                .iter()
                .find(|i| i.parsing == n)
                .map(|i| i.kind)
        });
        let one_file =
            one.is_some_and(|n| !n.starts_with("::") && !std::path::Path::new(n).is_dir());
        let mut rows = vec![Row::Item {
            label: t!("menu.open").into(),
            glyph: Some(Icon::Open),
            image: None,
            shortcut: Some("Enter".into()),
            bold: true,
            mark: Mark::None,
            enabled: true,
            act: Act::Open,
        }];
        if one_file {
            rows.push(Row::item(
                t!("menu.choose_app").into(),
                Icon::OpenWith,
                Act::ChooseApp,
            ));
        }
        if kind == Some(crate::platform::desk::ItemKind::RecycleBin) {
            rows.push(Row::item(
                t!("launcher.empty_recycle_bin").into(),
                Icon::Trash,
                Act::EmptyBin,
            ));
        }
        if files {
            rows.extend(archive_rows(names));
            rows.push(Row::Line);
            rows.push(Row::item(
                t!("menu.copy_as_path").into(),
                Icon::CopyPath,
                Act::CopyPath,
            ));
        }
        rows.push(Row::Line);
        rows.push(
            Row::item(t!("menu.properties").into(), Icon::Info, Act::Properties)
                .with_shortcut("Alt+Enter"),
        );
        rows
    }

    /// The file types came: an open empty-space menu's New lists them (it showed Folder and the
    /// text document until then).
    pub(super) fn refresh_new_row(&mut self) {
        let fresh = self.new_rows();
        let label: SharedString = t!("menu.new").into();
        let Some(menu) = self
            .menu
            .as_mut()
            .filter(|m| matches!(m.target, Target::Empty))
        else {
            return;
        };
        if let Some(row) = menu.rows.iter_mut().find(
            |r| matches!(r, Row::Sub { label: l, glyph: Some(Icon::Plus), .. } if *l == label),
        ) {
            *row = fresh;
        }
    }

    /// New: Folder, Shortcut, then the file types programs register (the text document always),
    /// as the file list's New lists them.
    fn new_rows(&self) -> Row {
        let mut rows = vec![
            Row::item(
                t!("menu.new_sub_folder").into(),
                Icon::FolderPlus,
                Act::NewFolder,
            )
            .with_shortcut("Ctrl+Shift+N"),
        ];
        let kinds = self.new_kinds.as_ref();
        if kinds.is_some_and(|k| k.shortcut.is_some()) {
            rows.push(Row::item(
                t!("menu.new_shortcut").into(),
                Icon::Link,
                Act::NewShortcut,
            ));
        }
        rows.push(Row::Line);
        let types = kinds.map_or(&[][..], |k| &k.types[..]);
        if !types.iter().any(|(kind, _)| kind.ext == ".txt") {
            rows.push(Row::item(
                t!("menu.new_text_file").into(),
                Icon::FileExt,
                Act::NewText,
            ));
        }
        for (kind, image) in types {
            rows.push(Row::Item {
                label: kind.label.clone().into(),
                glyph: image.is_none().then_some(Icon::PageLine),
                image: image.clone(),
                shortcut: None,
                bold: false,
                mark: Mark::None,
                enabled: true,
                act: Act::NewFile(kind.clone()),
            });
        }
        Row::Sub {
            label: t!("menu.new").into(),
            glyph: Some(Icon::Plus),
            image: None,
            enabled: true,
            rows: tidy(rows),
            lazy: None,
        }
    }

    /// Closes the menu; Windows' menu is released when nothing was chosen from it.
    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            if let Some(session) = menu.session {
                self.shell.release_shell_menu(session);
            }
            cx.notify();
        }
    }

    /// Runs `act` from the open menu, which closes first.
    pub(super) fn run_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        cx.notify();
        let names = match &menu.target {
            Target::Items(names) => names.clone(),
            Target::Empty => Vec::new(),
        };
        let owner = self.me;
        match act {
            Act::Windows(id) => {
                let Some(session) = menu.session else {
                    return;
                };
                let shell = Arc::clone(&self.shell);
                let at = menu.client_at;
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = shell.invoke_shell_menu(session, id, at, owner) {
                            log::warn!("desktop: a menu command failed: {err:?}");
                        }
                    })
                    .detach();
                return;
            }
            Act::Rename => {
                if let Some(name) = names.first() {
                    self.start_rename(name, window, cx);
                }
            }
            Act::Open => self.open_selected(cx),
            Act::Properties => {
                let shell = Arc::clone(&self.shell);
                let paths: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
                cx.background_executor()
                    .spawn(async move {
                        let _ = shell.show_properties(&paths, owner);
                    })
                    .detach();
            }
            Act::IconSize(px) => Self::change_view(cx, move || shell_desk::set_icon_size(px)),
            Act::Switch(switch, on) => {
                Self::change_view(cx, move || shell_desk::set_view_switch(switch, on));
            }
            Act::Sort(by, up) => Self::change_view(cx, move || shell_desk::sort_by(by, up)),
            Act::Refresh => self.reload(cx),
            Act::NewFolder | Act::NewFile(_) | Act::NewText | Act::NewShortcut => {
                self.make_new(act, menu.client_at, cx);
            }
            Act::Undo => self.undo_last(cx),
            Act::Cut => self.clip_selected(true),
            Act::Copy => self.clip_selected(false),
            Act::Delete => self.delete_selected(false, cx),
            Act::Paste => self.paste_here(cx),
            Act::ChooseApp | Act::CopyPath | Act::EmptyBin => self.item_act(&act, &names, cx),
            Act::Archive(archive) => archive_in_prostor(archive, &names),
            Act::Nothing => {}
            Act::Settings(uri) => {
                cx.background_executor()
                    .spawn(async move {
                        let _ = shell_desk::open_uri(uri);
                    })
                    .detach();
            }
        }
        if let Some(session) = menu.session {
            self.shell.release_shell_menu(session);
        }
    }

    /// New › a row: what it makes, put down where the menu was opened (`at`).
    fn make_new(&mut self, act: Act, at: (i32, i32), cx: &mut Context<Self>) {
        use super::create::NewThing;
        let thing = match act {
            Act::NewFolder => Some(NewThing::Folder),
            Act::NewFile(kind) => Some(NewThing::File(kind)),
            Act::NewText => Some(NewThing::File(super::create::text_document())),
            Act::NewShortcut => self
                .new_kinds
                .as_ref()
                .and_then(|k| k.shortcut.clone())
                .map(NewThing::File),
            _ => None,
        };
        if let Some(thing) = thing {
            self.create_new(thing, Some(at), cx);
        }
    }

    /// The items' own commands that ask Windows: Open with, Copy as path, Empty Recycle Bin.
    fn item_act(&self, act: &Act, names: &[String], cx: &mut Context<Self>) {
        let owner = self.me;
        let shell = Arc::clone(&self.shell);
        match act {
            Act::ChooseApp => {
                if let Some(path) = names.first().map(PathBuf::from) {
                    cx.background_executor()
                        .spawn(async move {
                            if let Err(err) = shell.choose_app(&path, owner) {
                                log::warn!("desktop: Open with didn't open: {err:?}");
                            }
                        })
                        .detach();
                }
            }
            Act::CopyPath => {
                let text = copy_as_path(names);
                crate::platform::spawn_thread("desk-copy-path", move || {
                    if let Err(err) = shell.set_clipboard_text(&text) {
                        log::warn!("desktop: the clipboard didn't take the paths: {err:?}");
                    }
                });
            }
            Act::EmptyBin => {
                let done = cx
                    .background_executor()
                    .spawn(async move { shell_desk::empty_recycle_bin_asking(owner) });
                cx.spawn(async move |this, cx| {
                    done.await;
                    let _ = this.update(cx, Self::reload);
                })
                .detach();
            }
            _ => {}
        }
    }

    /// Changes the shell's desktop view off the UI thread, then reads the desktop again.
    pub(super) fn change_view(
        cx: &mut Context<Self>,
        change: impl FnOnce() -> bool + Send + 'static,
    ) {
        let done = cx.background_executor().spawn(async move { change() });
        cx.spawn(async move |this, cx| {
            if done.await {
                // The shell arranges its view first; then the layout is read.
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            let _ = this.update(cx, Self::reload);
        })
        .detach();
    }

    /// Whether the pointer (at `at`, physical screen pixels) has left the point the menu opened at,
    /// and remembers when it has.
    fn pointer_moved_since_open(&mut self, at: (i32, i32)) -> bool {
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };
        if !menu.pointer_moved && at != menu.at {
            menu.pointer_moved = true;
        }
        menu.pointer_moved
    }

    /// Nothing of `level` lit (the pointer went to the button strip).
    fn unlight(&mut self, level: usize, cx: &mut Context<Self>) {
        if let Some(slot) = self.menu.as_mut().and_then(|m| m.lit.get_mut(level))
            && slot.take().is_some()
        {
            cx.notify();
        }
    }

    /// Row `ix` of `level` unlit when the pointer left it, if it is the one lit.
    fn unlight_row(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        if let Some(slot) = self.menu.as_mut().and_then(|m| m.lit.get_mut(level))
            && *slot == Some(ix)
        {
            *slot = None;
            cx.notify();
        }
    }

    /// The pointer rests on row `ix` of `level`: it lights; a submenu opens after a pause, a
    /// deeper one closes.
    fn rest_on(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if menu.lit.len() <= level {
            menu.lit.resize(level + 1, None);
        }
        menu.lit[level] = Some(ix);
        let opens = matches!(
            menu.level(level).get(ix),
            Some(Row::Sub { enabled: true, .. })
        );
        if menu.open.get(level) == Some(&ix) {
            menu.pending = None;
            cx.notify();
            return;
        }
        let serial = menu.serial;
        menu.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBMENU_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(menu) = this.menu.as_mut().filter(|m| m.serial == serial) {
                    menu.open.truncate(level);
                    if opens {
                        this.open_submenu(level, ix, cx);
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Opens the submenu of row `ix` of `level`, filling it from Windows first if it waits for
    /// that.
    fn open_submenu(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        menu.open.truncate(level);
        let lazy = match menu.level(level).get(ix) {
            Some(Row::Sub {
                enabled: true,
                lazy,
                ..
            }) => *lazy,
            _ => return,
        };
        menu.open.push(ix);
        menu.lit.truncate(level + 1);
        menu.lit.push(None);
        if let (Some(index), Some(session)) = (lazy, menu.session) {
            let shell = Arc::clone(&self.shell);
            let serial = menu.serial;
            let path = menu.open.clone();
            let fill = cx
                .background_executor()
                .spawn(async move { shell.fill_shell_submenu(session, index).ok() });
            cx.spawn(async move |this, cx| {
                let entries = fill.await.unwrap_or_default();
                let _ = this.update(cx, |this, cx| {
                    let Some(menu) = this.menu.as_mut().filter(|m| m.serial == serial) else {
                        return;
                    };
                    let mut strip = Strip::default();
                    let mut none = None;
                    let rows = windows_rows(&entries, false, &mut strip, &mut none);
                    let saved = std::mem::replace(&mut menu.open, path[..path.len() - 1].to_vec());
                    if let Some(level_rows) = menu.level_mut(path.len() - 1)
                        && let Some(Row::Sub {
                            rows: sub, lazy, ..
                        }) = level_rows.get_mut(path[path.len() - 1])
                    {
                        *sub = rows;
                        *lazy = None;
                    }
                    menu.open = saved;
                    menu.light_first_after_fill(path.len());
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Keys while the menu is open. Whether the key was the menu's.
    pub(super) fn menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };
        let level = menu.open.len();
        let rows = menu.level(level);
        let count = rows.len();
        let usable: Vec<usize> = (0..count).filter(|&i| rows[i].enabled()).collect();
        let lit = menu.lit.get(level).copied().flatten();
        let step = |forward: bool| -> Option<usize> {
            if usable.is_empty() {
                return None;
            }
            let at = lit.and_then(|l| usable.iter().position(|&u| u == l));
            Some(match (at, forward) {
                (None, true) => usable[0],
                (None, false) => usable[usable.len() - 1],
                (Some(p), true) => usable[(p + 1) % usable.len()],
                (Some(p), false) => usable[(p + usable.len() - 1) % usable.len()],
            })
        };
        match key {
            "down" | "up" => {
                let next = step(key == "down");
                if menu.lit.len() <= level {
                    menu.lit.resize(level + 1, None);
                }
                menu.lit[level] = next;
            }
            "right" => {
                if let Some(ix) = lit {
                    self.open_submenu(level, ix, cx);
                    if let Some(menu) = self.menu.as_mut() {
                        let first = menu.level(level + 1).iter().position(Row::enabled);
                        if let Some(slot) = menu.lit.get_mut(level + 1) {
                            *slot = first;
                        }
                    }
                }
            }
            "left" => {
                if level > 0 {
                    menu.open.truncate(level - 1);
                    menu.lit.truncate(level);
                }
            }
            "escape" => {
                if level > 0 {
                    menu.open.truncate(level - 1);
                    menu.lit.truncate(level);
                } else {
                    self.close_menu(cx);
                }
            }
            "enter" | "space" => {
                if let Some(ix) = lit {
                    match rows.get(ix).cloned() {
                        Some(Row::Item {
                            act, enabled: true, ..
                        }) => self.run_act(act, window, cx),
                        Some(Row::Sub { enabled: true, .. }) => self.open_submenu(level, ix, cx),
                        _ => {}
                    }
                }
            }
            _ => return true,
        }
        cx.notify();
        true
    }

    /// The menu's windows: opens the levels that aren't open yet (outer first), after this
    /// frame, since a popup draws its level as it opens.
    pub(super) fn sync_menu_popups(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let open = &menu.open;
        let still = menu
            .popups
            .iter()
            .enumerate()
            .take_while(|(level, popup)| *level <= open.len() && popup.path[..] == open[..*level])
            .count();
        menu.popups.truncate(still);
        if menu.waiting.is_some()
            || menu.popups.len() > menu.open.len()
            || menu.opening
            || menu.failed
        {
            return;
        }
        menu.opening = true;
        let this = cx.weak_entity();
        App::defer(cx, move |cx| Self::open_menu_popups(&this, cx));
    }

    fn open_menu_popups(this: &WeakEntity<Self>, cx: &mut App) {
        while let Ok(Some((serial, path, owner, anchor, group))) =
            this.update(cx, |this, _| this.next_menu_popup())
        {
            let content: crate::popup::Content = {
                let (this, path) = (this.clone(), path.clone());
                Rc::new(move |max_h, _, cx| {
                    this.update(cx, |this, cx| this.menu_panel(serial, &path, max_h, cx))
                        .ok()
                        .flatten()
                })
            };
            let dismiss: crate::popup::Dismiss = {
                let this = this.clone();
                Rc::new(move |cx| {
                    let _ = this.update(cx, Self::close_menu);
                })
            };
            let state = crate::popup::open(owner, anchor, &group, content, dismiss, true, cx);
            let kept = this
                .update(cx, |this, _| {
                    let Some(menu) = this.menu.as_mut().filter(|m| m.serial == serial) else {
                        return false;
                    };
                    let Some(state) = state else {
                        menu.failed = true;
                        return false;
                    };
                    if menu.popups.len() != path.len() || !menu.open.starts_with(&path) {
                        return false;
                    }
                    menu.popups.push(LevelPopup { path, state });
                    true
                })
                .unwrap_or(false);
            if !kept {
                break;
            }
        }
        let _ = this.update(cx, |this, _| {
            if let Some(menu) = this.menu.as_mut() {
                menu.opening = false;
            }
        });
    }

    /// The next level to open a window for: its menu, path, owner, place and group.
    fn next_menu_popup(
        &self,
    ) -> Option<(
        u64,
        Vec<usize>,
        AnyWindowHandle,
        crate::popup::Anchor,
        crate::popup::Group,
    )> {
        let menu = self.menu.as_ref()?;
        let level = menu.popups.len();
        let path = menu.open.get(..level)?.to_vec();
        let anchor = match level.checked_sub(1) {
            None => crate::popup::Anchor::At(menu.at.0, menu.at.1),
            Some(parent) => {
                let key = (parent, path[parent]);
                let geometry = Rc::downgrade(&menu.geometry);
                crate::popup::Anchor::Beside {
                    parent: Rc::downgrade(&menu.popups[parent].state),
                    row: Rc::new(move || geometry.upgrade()?.borrow().get(&key).copied()),
                    pad: theme::s_4(),
                }
            }
        };
        Some((menu.serial, path, menu.owner, anchor, menu.group.clone()))
    }

    /// One level's panel, as Windows 11 draws a menu: rounded, the row of icon buttons on top of
    /// an items' menu, then the rows. Fades in.
    fn menu_panel(
        &mut self,
        serial: u64,
        path: &[usize],
        max_h: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self
            .menu
            .as_ref()
            .filter(|m| m.serial == serial && m.open.starts_with(path))?;
        let level = path.len();
        let rows = menu.level(level);
        let lit = menu.lit.get(level).copied().flatten();
        let open_here = menu.open.get(level).copied();
        let owner = Some(menu.owner);
        // The column of marks and pictures shows when any row has one.
        let marks = rows.iter().any(|r| match r {
            Row::Item {
                mark, glyph, image, ..
            } => *mark != Mark::None || glyph.is_some() || image.is_some(),
            Row::Sub { glyph, image, .. } => glyph.is_some() || image.is_some(),
            Row::Line => false,
        });
        let strip = (level == 0).then(|| menu.strip.clone()).flatten();
        let geometry = Rc::clone(&menu.geometry);
        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 1);
        if let Some(strip) = strip.filter(|s| s.buttons().iter().any(|(_, _, act)| act.is_some())) {
            children.push(Self::strip_view(&strip, owner, cx));
        }
        let shape = RowShape {
            level,
            lit,
            open_here,
            marks,
            owner,
            geometry: &geometry,
        };
        for (ix, row) in rows.iter().enumerate() {
            children.push(Self::row_element(row, ix, &shape, cx));
        }
        let id = path
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(".");
        Some(
            div()
                .id(("desk-menu", level))
                .occlude()
                .min_w(theme::scaled_px(260.))
                .max_w(theme::scaled_px(440.))
                .max_h(max_h)
                .flex()
                .flex_col()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_13())
                .text_color(theme::text())
                .child(
                    div()
                        .id(("desk-menu-rows", level))
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(children),
                )
                .with_animation(
                    ElementId::Name(format!("desk-menu-{serial}-{id}").into()),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    /// One row of a level: a line, a command, or a submenu's row.
    fn row_element(
        row: &Row,
        ix: usize,
        shape: &RowShape<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let level = shape.level;
        match row {
            Row::Line => div()
                .h(px(1.))
                .my(theme::s_4())
                .mx(theme::s_8())
                .bg(theme::line())
                .into_any_element(),
            Row::Item {
                label,
                glyph,
                image,
                shortcut,
                bold,
                mark,
                enabled,
                act,
            } => {
                let act = act.clone();
                let mut r = MenuRow::new(("desk-menu-row", level * 1000 + ix), label.clone())
                    .marks(shape.marks)
                    .checked(*mark != Mark::None)
                    .bold(*bold)
                    .disabled(!*enabled)
                    .highlighted(shape.lit == Some(ix))
                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                        let at = crate::popup::to_screen(window, window.mouse_position());
                        if *hovered && this.pointer_moved_since_open(at) {
                            this.rest_on(level, ix, cx);
                        } else if !*hovered {
                            // Left for no other row (the strip, outside): it doesn't stay lit.
                            this.unlight_row(level, ix, cx);
                        }
                    }))
                    .on_click(crate::popup::listener_in(
                        shape.owner,
                        cx,
                        move |this, _: &gpui::ClickEvent, window, cx| {
                            this.run_act(act.clone(), window, cx);
                        },
                    ));
                r = row_look(r, *glyph, image.clone());
                if let Some(keys) = shortcut {
                    r = r.shortcut(keys.clone());
                }
                measured(r.into_div(), shape.geometry, (level, ix))
            }
            Row::Sub {
                label,
                glyph,
                image,
                enabled,
                ..
            } => {
                let r = MenuRow::new(("desk-menu-row", level * 1000 + ix), label.clone())
                    .marks(shape.marks)
                    .disabled(!*enabled)
                    .highlighted(shape.lit == Some(ix) || shape.open_here == Some(ix))
                    .submenu(false)
                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                        let at = crate::popup::to_screen(window, window.mouse_position());
                        if *hovered && this.pointer_moved_since_open(at) {
                            this.rest_on(level, ix, cx);
                        }
                    }))
                    .on_click(crate::popup::listener_in(
                        shape.owner,
                        cx,
                        move |this, _: &gpui::ClickEvent, _, cx| {
                            this.open_submenu(level, ix, cx);
                        },
                    ));
                measured(
                    row_look(r, *glyph, image.clone()).into_div(),
                    shape.geometry,
                    (level, ix),
                )
            }
        }
    }

    /// The row of labelled icon buttons on top of an items' menu, as Windows 11's (labelled, so
    /// what each does reads at once).
    fn strip_view(
        strip: &Strip,
        owner: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .mx(theme::s_4())
            .mb(theme::s_4())
            .pb(theme::s_4())
            .border_b_1()
            .border_color(theme::line())
            .flex()
            .gap(theme::s_2())
            .children(
                strip
                    .buttons()
                    .into_iter()
                    // Only what works for these items shows, as in Windows' menu.
                    .filter(|(_, _, act)| act.is_some())
                    .enumerate()
                    .map(|(ix, (glyph, label, act))| {
                        let enabled = act.is_some();
                        // At least a button's width and as wide as its label needs, on one
                        // line ("Переименовать" broke in two); one button alone (the Recycle
                        // Bin's Rename) stays a button.
                        div()
                            .id(("desk-menu-action", ix))
                            .min_w(theme::scaled_px(STRIP_BUTTON_W))
                            .px(theme::s_6())
                            .flex_none()
                            .whitespace_nowrap()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(theme::s_2())
                            .py(theme::s_4())
                            .rounded(theme::r_8())
                            .text_size(theme::fs_11())
                            .text_color(if enabled {
                                theme::text_muted()
                            } else {
                                theme::text_disabled()
                            })
                            .when(enabled, |d| d.hover(|s| s.bg(theme::wash())))
                            // On the strip no row is the one in hand any more.
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.unlight(0, cx);
                                }
                            }))
                            .child(
                                gpui::svg()
                                    .path(glyph.path())
                                    .size(theme::icon())
                                    .text_color(if enabled {
                                        if glyph == Icon::Trash {
                                            theme::danger()
                                        } else {
                                            theme::text()
                                        }
                                    } else {
                                        theme::text_disabled()
                                    }),
                            )
                            .child(label)
                            .when_some(act, |d, act| {
                                d.on_click(crate::popup::listener_in(
                                    owner,
                                    cx,
                                    move |this, _: &gpui::ClickEvent, window, cx| {
                                        this.run_act(act.clone(), window, cx);
                                    },
                                ))
                            })
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }
}

/// What every row of a level is drawn with.
struct RowShape<'a> {
    level: usize,
    /// The row lit, and the row whose submenu is open.
    lit: Option<usize>,
    open_here: Option<usize>,
    /// Some row has a mark: all leave room for one.
    marks: bool,
    owner: Option<AnyWindowHandle>,
    geometry: &'a Geometry,
}

/// A row's picture: Windows' own icon for its entry, else the command's glyph.
fn row_look(row: MenuRow, glyph: Option<Icon>, image: Option<Arc<RenderImage>>) -> MenuRow {
    match (image, glyph) {
        (Some(image), _) => row.icon_element(img(image).size(theme::icon()).flex_none()),
        (None, Some(glyph)) => row.icon(glyph),
        (None, None) => row,
    }
}

/// A row that records where it was drawn, for its submenu to open beside it.
fn measured(
    row: gpui::Stateful<gpui::Div>,
    geometry: &Geometry,
    key: (usize, usize),
) -> AnyElement {
    let geometry = Rc::clone(geometry);
    row.relative()
        .child(
            canvas(
                move |bounds, _, _| {
                    geometry.borrow_mut().insert(key, bounds);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .into_any_element()
}

/// "Show more options" with `rows` (Windows' entries, or a row saying they are being read).
/// The folder all of `names` are in, when they share one (the user's desktop or the public one).
fn one_folder(names: &[String]) -> Option<PathBuf> {
    let folder = std::path::Path::new(names.first()?).parent()?;
    names
        .iter()
        .all(|n| std::path::Path::new(n).parent() == Some(folder))
        .then(|| folder.to_path_buf())
}

/// The files' menu's archive rows for the desktop's items `names` (files, not the shell's own
/// items): extract the archive, compress to zip and to 7z, "Compress…". Run by Prostor's
/// explorer ([`archive_in_prostor`]).
fn archive_rows(names: &[String]) -> Vec<Row> {
    use crate::instance::ArchiveAct as A;
    let Some(folder) = one_folder(names) else {
        return Vec::new();
    };
    let mut rows = vec![Row::Line];
    if let [one] = names {
        let path = std::path::Path::new(one);
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if let Some(kind) = arke_core::archive::archive_kind(&name)
            && !path.is_dir()
        {
            if !kind.single() {
                let folder = arke_core::archive::folder_name_for(&name);
                rows.push(Row::item(
                    t!("menu.extract_to", name = folder).into(),
                    Icon::Zip,
                    Act::Archive(A::ExtractTo),
                ));
            }
            rows.push(Row::item(
                t!("menu.extract_here").into(),
                Icon::Zip,
                Act::Archive(A::ExtractHere),
            ));
        }
    }
    let targets: Vec<(PathBuf, bool)> = names
        .iter()
        .map(|n| (PathBuf::from(n), std::path::Path::new(n).is_dir()))
        .collect();
    let stem = crate::explorer::zip_stem_for_targets(Some(&folder), &targets);
    rows.push(Row::item(
        t!("menu.compress", name = format!("{stem}.zip")).into(),
        Icon::Zip,
        Act::Archive(A::Zip),
    ));
    rows.push(Row::item(
        t!("menu.compress", name = format!("{stem}.7z")).into(),
        Icon::Zip,
        Act::Archive(A::SevenZip),
    ));
    rows.push(Row::item(
        t!("menu.compress_with").into(),
        Icon::Zip,
        Act::Archive(A::Choose),
    ));
    rows
}

/// Hands the archive row's `act` on the desktop's items `names` to the resident Prostor, which
/// runs it in a window showing their folder (`open_request::archive_items`). Off the UI thread:
/// the pipe can wait.
fn archive_in_prostor(act: crate::instance::ArchiveAct, names: &[String]) {
    use crate::instance::{CLIENT_TIMEOUT, Request, SendOutcome, send};
    let Some(folder) = one_folder(names) else {
        return;
    };
    let items: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
    crate::platform::spawn_thread("desk-archive", move || {
        let request = Request::Archive { act, folder, items };
        let outcome = send(&request, CLIENT_TIMEOUT);
        if outcome != SendOutcome::Delivered {
            log::warn!("desktop: Prostor didn't take the archive request ({outcome:?})");
        }
    });
}

fn more_options(rows: Vec<Row>) -> Row {
    Row::Sub {
        label: t!("menu.more_options").into(),
        glyph: Some(Icon::More),
        image: None,
        enabled: true,
        rows,
        lazy: None,
    }
}

/// The row "Show more options" has while Windows' entries are read.
fn loading_row() -> Row {
    Row::Item {
        label: t!("menu.loading").into(),
        glyph: None,
        image: None,
        shortcut: None,
        bold: false,
        mark: Mark::None,
        enabled: false,
        act: Act::Nothing,
    }
}

/// The row "Show more options" has when Windows has nothing more.
fn nothing_row() -> Row {
    Row::Item {
        label: t!("menu.no_more_options").into(),
        glyph: None,
        image: None,
        shortcut: None,
        bold: false,
        mark: Mark::None,
        enabled: false,
        act: Act::Nothing,
    }
}

/// Windows' "Copy as path": each path in quotes, one per line.
fn copy_as_path(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// Whether `entry` is Windows' own New (its Folder row's verb tells, or, while it isn't filled
/// yet, its name): the desktop has its own.
fn is_windows_new(entry: &ShellMenuEntry) -> bool {
    let ShellMenuEntry::Submenu {
        label, children, ..
    } = entry
    else {
        return false;
    };
    let by_verb = children.iter().any(|c| {
        matches!(c, ShellMenuEntry::Item { verb: Some(verb), .. } if verb.eq_ignore_ascii_case("NewFolder"))
    });
    let plain = |s: &str| s.replace('&', "").trim().to_lowercase();
    by_verb || (children.is_empty() && plain(label) == plain(&t!("menu.new")))
}

/// Windows' menu entries as rows. On the top level, the commands the icon buttons do (cut, copy,
/// rename, share, delete) go to `strip` and Properties to `properties` (it goes last).
fn windows_rows(
    entries: &[ShellMenuEntry],
    top: bool,
    strip: &mut Strip,
    properties: &mut Option<Row>,
) -> Vec<Row> {
    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            ShellMenuEntry::Separator => rows.push(Row::Line),
            ShellMenuEntry::Item {
                id,
                verb,
                label,
                enabled,
                checked,
                default,
                icon,
                ..
            } => {
                let verb = verb.as_deref().map(str::to_ascii_lowercase);
                if top && *enabled {
                    match verb.as_deref() {
                        Some("cut") => {
                            strip.cut = Some(Act::Windows(*id));
                            continue;
                        }
                        Some("copy") => {
                            strip.copy = Some(Act::Windows(*id));
                            continue;
                        }
                        Some("delete") => {
                            strip.delete = Some(Act::Windows(*id));
                            continue;
                        }
                        Some("rename") => {
                            strip.rename = Some(Act::Rename);
                            continue;
                        }
                        Some("windows.modernshare" | "share") => {
                            strip.share = Some(Act::Windows(*id));
                            continue;
                        }
                        _ => {}
                    }
                }
                let rename = verb.as_deref() == Some("rename");
                let row = Row::Item {
                    label: label.clone().into(),
                    glyph: None,
                    image: icon.clone().and_then(crate::media::to_render_image),
                    shortcut: None,
                    bold: *default,
                    mark: if *checked { Mark::Check } else { Mark::None },
                    enabled: *enabled,
                    act: if rename {
                        Act::Rename
                    } else {
                        Act::Windows(*id)
                    },
                };
                if top && verb.as_deref() == Some("properties") {
                    *properties = Some(row);
                } else {
                    rows.push(row);
                }
            }
            ShellMenuEntry::Submenu {
                label,
                enabled,
                icon,
                children,
                lazy,
                ..
            } => rows.push(Row::Sub {
                label: label.clone().into(),
                glyph: None,
                image: icon.clone().and_then(crate::media::to_render_image),
                enabled: *enabled,
                rows: windows_rows(children, false, strip, properties),
                lazy: *lazy,
            }),
        }
    }
    tidy(rows)
}

/// No line first, last or twice in a row.
fn tidy(rows: Vec<Row>) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::with_capacity(rows.len());
    for row in rows {
        if row.is_line() && out.last().is_none_or(Row::is_line) {
            continue;
        }
        out.push(row);
    }
    if out.last().is_some_and(Row::is_line) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, verb: Option<&str>, label: &str) -> ShellMenuEntry {
        ShellMenuEntry::Item {
            id,
            verb: verb.map(str::to_owned),
            label: label.to_owned(),
            access: None,
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        }
    }

    #[test]
    fn the_icon_buttons_take_their_commands_and_properties_goes_last() {
        let entries = vec![
            item(1, Some("open"), "Open"),
            item(2, Some("cut"), "Cut"),
            item(3, Some("copy"), "Copy"),
            ShellMenuEntry::Separator,
            item(4, Some("properties"), "Properties"),
            item(5, None, "Scan with antivirus"),
            item(6, Some("delete"), "Delete"),
            item(7, Some("rename"), "Rename"),
        ];
        let mut strip = Strip::default();
        let mut properties = None;
        let rows = windows_rows(&entries, true, &mut strip, &mut properties);
        let labels: Vec<String> = rows
            .iter()
            .map(|r| match r {
                Row::Item { label, .. } | Row::Sub { label, .. } => label.to_string(),
                Row::Line => "-".to_owned(),
            })
            .collect();
        assert_eq!(labels, ["Open", "-", "Scan with antivirus"]);
        assert_eq!(strip.cut, Some(Act::Windows(2)));
        assert_eq!(strip.copy, Some(Act::Windows(3)));
        assert_eq!(strip.delete, Some(Act::Windows(6)));
        assert_eq!(strip.rename, Some(Act::Rename), "Windows offers it");
        assert!(properties.is_some());
        // An item Windows doesn't rename: no Rename button.
        let mut strip = Strip::default();
        let _ = windows_rows(&entries[..6], true, &mut strip, &mut None);
        assert_eq!(strip.rename, None);
    }

    #[test]
    fn lines_never_start_end_or_double() {
        let rows = tidy(vec![
            Row::Line,
            Row::item("a".into(), Icon::Open, Act::Open),
            Row::Line,
            Row::Line,
            Row::item("b".into(), Icon::Open, Act::Open),
            Row::Line,
        ]);
        assert_eq!(rows.len(), 3);
        assert!(rows[1].is_line());
    }
}
