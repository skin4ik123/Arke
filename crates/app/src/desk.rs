//! Arke's own desktop (`arke.exe --desk`, docs/fork/SHELL.md): a window laid into the shell's
//! desktop view, over its icon list, that draws the wallpaper and the desktop's items where
//! Windows has them, and works them as the shell's desktop does.
//!
//! It runs in a process of its own, so a desktop that stops can't take a file window with it.
//! Its window presents through DirectComposition like Arke's others: checked on Windows 10's and
//! 11's shells, a child of Explorer's desktop view shows it as a top-level window does.

mod cache;
mod create;
mod dnd;
mod history;
mod items;
mod menu;
mod pick;
mod rename;
mod taskbar;
mod wallpaper;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, QuitMode, Render, RenderImage, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, point, prelude::*,
    px, rgb, size,
};
use gpui_platform::application;

use arke_core::takeover::Target;

use crate::assets::Assets;
use crate::platform::desk::{self as shell_desk, DeskChange, DeskLayout, Wallpaper, WallpaperFit};
use crate::platform::types::WindowRef;
use crate::theme;
use items::{Chosen, Geometry, Look};
use pick::{Pick, Way};

/// The argument that starts the desktop's process.
pub(crate) const ARG: &str = "--desk";

/// The word after [`ARG`] naming the resident Prostor's process that started this one
/// (`host=<pid>`, from `desk_host.rs`).
const HOST: &str = "host=";

/// The word after [`ARG`] naming the process `pid` as the one that started the desktop's.
pub(crate) fn host_word(pid: u32) -> String {
    format!("{HOST}{pid}")
}

/// The process that started the desktop's, as `words` (after [`ARG`]) name it.
pub(crate) fn host_of(words: &[String]) -> Option<u32> {
    words
        .iter()
        .find_map(|w| w.strip_prefix(HOST)?.parse().ok())
}

/// What the desktop's process draws: Arke's desktop, its taskbar, or both. Named after [`ARG`]
/// (`--desk desktop taskbar`); `--desk` alone is the desktop, as before there was a taskbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Parts {
    pub(crate) desktop: bool,
    pub(crate) taskbar: bool,
}

impl Parts {
    const DESKTOP: &'static str = "desktop";
    const TASKBAR: &'static str = "taskbar";

    /// The parts named by the words after [`ARG`].
    pub(crate) fn from_words(words: &[String]) -> Self {
        if words.iter().all(|w| w.starts_with(HOST)) {
            return Self {
                desktop: true,
                taskbar: false,
            };
        }
        Self {
            desktop: words.iter().any(|w| w == Self::DESKTOP),
            taskbar: words.iter().any(|w| w == Self::TASKBAR),
        }
    }

    /// The words that name these parts after [`ARG`].
    pub(crate) fn words(self) -> Vec<&'static str> {
        [(self.desktop, Self::DESKTOP), (self.taskbar, Self::TASKBAR)]
            .into_iter()
            .filter_map(|(on, word)| on.then_some(word))
            .collect()
    }

    /// Whether there is anything to draw.
    pub(crate) const fn any(self) -> bool {
        self.desktop || self.taskbar
    }
}

/// The labels' font: the one Windows draws desktop labels in.
const LABEL_FONT: &str = "Segoe UI";

/// How long typed letters count as one name being typed.
const TYPING_PAUSE: Duration = Duration::from_millis(1000);

/// After the screens or the work area changed, when the desktop fits itself to the shell's
/// view again (the view is sized after the change is told).
const SCREENS_SETTLE: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(2)];

/// After the screens changed (and [`SCREENS_SETTLE`]), how often the shell's layout is looked at
/// until the shell is done with it, and the longest the icons wait for that. Windows 10 lays the
/// icons out on what screens are left while a monitor sleeps, and puts them back many seconds after
/// it woke; read once at a fixed moment, the icons stayed where the shell had them for a while.
const SCREENS_LOOK: Duration = Duration::from_secs(1);
const SCREENS_WAIT_MAX: Duration = Duration::from_secs(20);
/// How long screens seen before wait for the shell to put their icons back where they were
/// before another layout it keeps is taken.
const SCREENS_KEPT_WAIT: Duration = Duration::from_secs(8);

/// How many sets of screens' layouts are kept ([`Desk::layouts_by_screens`]).
const SCREENS_KEPT: usize = 6;

/// A set of screens, as a layout belongs to it: each screen's place, size and scale.
type ScreensKey = Vec<((i32, i32, i32, i32), u32)>;

/// After the screens changed (`change`, at `started`) and the window was fitted: the shell is
/// looked at every second for [`SCREENS_WAIT_MAX`], and its layout taken when it is done.
/// A monitor coming back has Windows lay the icons out for a while on what screens were left,
/// then put them back (Windows 10 many seconds later). Screens seen before (`kept`) show their
/// icons where they were meanwhile: the shell's layout is taken once it has them there too, or
/// once it has kept another for [`SCREENS_KEPT_WAIT`] (two looks a second apart agree). New
/// screens take it as soon as two looks agree. A layout the shell changes again within the time
/// is taken again; none taken at all, it is taken at the end.
async fn follow_shell(
    this: &WeakEntity<Desk>,
    change: u32,
    kept: Option<DeskLayout>,
    started: Instant,
    cx: &mut gpui::AsyncApp,
) {
    let mut last: Option<DeskLayout> = None;
    let mut taken: Option<DeskLayout> = None;
    loop {
        cx.background_executor().timer(SCREENS_LOOK).await;
        let current = this.update(cx, |this, _| this.screens_changes == change);
        if !matches!(current, Ok(true)) {
            return;
        }
        let waited = started.elapsed();
        if waited >= SCREENS_WAIT_MAX {
            if taken.is_none() {
                let _ = take_shell_layout(this, change, waited, "waited the longest", cx);
            }
            return;
        }
        let Some(read) = cx
            .background_executor()
            .spawn(async { shell_desk::layout() })
            .await
        else {
            last = None;
            continue;
        };
        let settled = last.as_ref() == Some(&read);
        let back = kept.as_ref().is_some_and(|k| same_places(&read, k));
        let why = if back {
            "where they were"
        } else if settled && (kept.is_none() || waited >= SCREENS_KEPT_WAIT) {
            "settled"
        } else {
            ""
        };
        if !why.is_empty() && taken.as_ref() != Some(&read) {
            if !take_shell_layout(this, change, waited, why, cx) {
                return;
            }
            taken = Some(read.clone());
        }
        last = Some(read);
    }
}

/// The desktop reads the shell's layout and draws it ([`follow_shell`]); `false` when the screens
/// changed again meanwhile, or the desktop is gone.
fn take_shell_layout(
    this: &WeakEntity<Desk>,
    change: u32,
    waited: Duration,
    why: &str,
    cx: &mut gpui::AsyncApp,
) -> bool {
    this.update(cx, |this, cx| {
        if this.screens_changes != change {
            return false;
        }
        log::info!(
            "desktop: the shell's layout taken {:.1} s after the screens changed ({why})",
            waited.as_secs_f32()
        );
        this.hold_layout_until = None;
        this.reload(cx);
        true
    })
    .unwrap_or(false)
}

/// The screens there are now, as a [`ScreensKey`].
fn screens_key() -> ScreensKey {
    shell_desk::screens()
        .iter()
        .map(|s| (s.whole, s.scale.to_bits()))
        .collect()
}

/// Whether the shell has the icons of `read` where `kept` has them: those in both at the same
/// places (an item added or deleted meanwhile doesn't count), the same spacing.
fn same_places(read: &DeskLayout, kept: &DeskLayout) -> bool {
    let kept_at: HashMap<&str, (i32, i32)> = kept
        .items
        .iter()
        .map(|i| (i.parsing.as_str(), i.at))
        .collect();
    read.spacing == kept.spacing
        && read
            .items
            .iter()
            .all(|i| kept_at.get(i.parsing.as_str()).is_none_or(|at| *at == i.at))
}

/// How long after the last change the cache is written.
const SAVE_PAUSE: Duration = Duration::from_secs(2);

/// The icons' side in physical pixels for `layout` at `scale`.
fn icon_px_of(layout: &DeskLayout, scale: f32) -> u32 {
    (Geometry::new(layout, scale).icon.as_f32() * scale.max(1.)).round() as u32
}

/// How often the desktop checks, while it has the keyboard, whether it still has it.
const KEYBOARD_CHECK: Duration = Duration::from_millis(300);

/// Starts Arke's desktop and taskbar, as `words` (after [`ARG`]) name them, and runs them until
/// the process is ended.
pub(crate) fn run(words: &[String]) -> std::process::ExitCode {
    // Into the same log as the resident Arke (every Arke process writes there): without it what
    // the desktop and taskbar say went nowhere, a crash's panic line too.
    crate::crashlog::init();
    log::info!("desktop: started ({})", words.join(" "));
    let parts = Parts::from_words(words);
    if let Some(host) = host_of(words)
        && !end_with_host(host)
    {
        log::warn!("desktop: the process that started it is gone already");
        return std::process::ExitCode::FAILURE;
    }
    // One desktop at a time: one still ending (giving Windows' taskbar back after its Prostor
    // ended) finishes before this one hides it again.
    if !crate::platform::sys::one_at_a_time("Prostor.Desk", std::time::Duration::from_secs(15)) {
        log::warn!("desktop: another one is still running");
        return std::process::ExitCode::FAILURE;
    }
    crate::platform::sys::refresh_ui_settings();
    // Never slowed as a background process: its windows are never the one in front.
    crate::platform::sys::set_full_speed();
    rust_i18n::set_locale(&crate::platform::sys::ui_locale());
    // Started with Windows, the shell may not have made its desktop yet.
    let view = if parts.desktop { wait_for_view() } else { None };
    if view.is_none() && !parts.taskbar {
        return std::process::ExitCode::FAILURE;
    }
    let app = application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        // The rename box's editing keys (arrows, Backspace, Ctrl+A...).
        crate::text_input::bind_keys(cx);
        follow_look(cx);
        let current: Current = Rc::default();
        if let Some(view) = view {
            open(view, &current, cx);
        } else if parts.desktop {
            // A slow logon: the shell's desktop came later than the wait. Looked for until it
            // is there, then laid into.
            let current = Rc::clone(&current);
            cx.spawn(async move |cx| {
                loop {
                    let view = cx
                        .background_executor()
                        .spawn(async { wait_for_view() })
                        .await;
                    if let Some(view) = view {
                        let opened = current
                            .borrow()
                            .as_ref()
                            .is_some_and(|(_, d)| d.upgrade().is_some());
                        if !opened {
                            cx.update(|cx| open(view, &current, cx));
                        }
                        break;
                    }
                }
            })
            .detach();
        }
        let bars = parts.taskbar.then(|| taskbar::start(cx));
        follow_changes(current, parts.desktop, bars, cx);
    });
    std::process::ExitCode::SUCCESS
}

/// Ends this process when the resident Prostor's (`host`) ends, however that one ends: a crash or
/// Task Manager leaves it no time to put Windows' taskbar back, so this process does that first.
/// (Quitting Prostor ends this process itself, then puts the taskbar back: `desk_host.rs`.) False
/// when `host` can't be waited for.
fn end_with_host(host: u32) -> bool {
    // The number may be another program's by now (the host ended and Windows gave its number
    // out again): only this exe running under it is the host.
    // Only a program known to be another stops it: one whose file can't be read is waited on.
    if let (Ok(ours), Some(theirs)) = (std::env::current_exe(), crate::instance::process_exe(host))
        && !crate::instance::same_file(&ours, &theirs)
    {
        return false;
    }
    crate::platform::sys::when_process_ends(host, || {
        crate::platform::desk::let_native_go();
        // Windows' own notification area answers the taskbar's questions again.
        crate::platform::desk::tray_step_aside();
        crate::desk_host::give_taskbar_back_watching();
        log::info!("desktop: Prostor ended; Windows' taskbar is back");
        std::process::exit(0);
    })
}

/// The picture of what a desktop file holds, shown instead of its icon as on Windows' desktop:
/// pictures, videos and PDFs; documents keep their icons. Not a file only in the cloud (reading it
/// would download it) nor one too big to read quickly. PDFs and videos are drawn in the
/// thumbnail host's process. Background thread.
fn content_thumbnail(
    shell: &dyn crate::shell::Shell,
    path: &Path,
    side: u32,
) -> Option<arke_core::thumbs::Thumbnail> {
    use arke_core::filetype::{
        FileKind, MAX_PDF_THUMBNAIL_SOURCE, MAX_THUMBNAIL_SOURCE, kind_for_extension,
    };
    use std::os::windows::fs::MetadataExt as _;
    // FILE_ATTRIBUTE_OFFLINE, _RECALL_ON_OPEN, _RECALL_ON_DATA_ACCESS: in the cloud only.
    const IN_THE_CLOUD: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let kind = kind_for_extension(&ext);
    if !matches!(kind, FileKind::Image | FileKind::Video | FileKind::Pdf) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.file_attributes() & IN_THE_CLOUD != 0 {
        return None;
    }
    match kind {
        // HEIC, HEIF and AVIF: the thumbnail host's, as in the explorer (Prostor's own HEIC
        // decoder there, else Windows' provider); this process's decoders can't read them.
        FileKind::Image if arke_core::filetype::is_shell_image_extension(&ext) => {
            shell.video_thumbnail(path, side).ok().flatten()
        }
        FileKind::Image if meta.len() <= MAX_THUMBNAIL_SOURCE => {
            let bytes = std::fs::read(path).ok()?;
            arke_core::thumbs::decode_thumbnail(&bytes, side).ok()
        }
        FileKind::Pdf if meta.len() <= MAX_PDF_THUMBNAIL_SOURCE => {
            shell.pdf_thumbnail(path, side).ok().flatten()
        }
        FileKind::Video => shell.video_thumbnail(path, side).ok().flatten(),
        _ => None,
    }
}

/// How long the shell is given to lay its desktop out again after the work area changed, before
/// [`put_items_back`] looks.
const ITEMS_SETTLE: Duration = Duration::from_millis(800);

/// On Windows 10, the extensions of `layout`'s files whose icon is one of Windows' own (of the
/// older look) and that Prostor draws a kind of, or that no program took (Windows' blank
/// document): drawn in Prostor's (Windows 11's) look. Reads the registry: a background thread's
/// work.
fn own_types(layout: &DeskLayout) -> HashSet<String> {
    use arke_core::filetype::redraws_windows_type;
    if !shell_desk::windows_10() {
        return HashSet::new();
    }
    let mut seen = HashSet::new();
    layout
        .items
        .iter()
        .filter(|item| item.kind == shell_desk::ItemKind::Other)
        .filter_map(file_type)
        .filter(|ext| seen.insert(ext.clone()))
        .filter(|ext| {
            redraws_windows_type(
                ext,
                crate::platform::sys::registered_default_icon(ext).as_deref(),
                crate::platform::sys::extension_is_registered(ext),
            )
        })
        .collect()
}

/// The type of the file `item` is: its extension, lowercase, empty for a file without one.
/// `None` for an item that is not a file (This PC, a library).
fn file_type(item: &shell_desk::DeskItem) -> Option<String> {
    let path = Path::new(&item.parsing);
    if item.parsing.starts_with("::") || !path.is_absolute() {
        return None;
    }
    Some(
        path.extension()
            .map_or_else(String::new, |e| e.to_string_lossy().to_ascii_lowercase()),
    )
}

/// On Windows 10, `layout`'s plain folders ([`items::plain_folder`]), drawn as Windows 11's
/// folder: not one with an icon of its own (its `desktop.ini` names one, as Properties ›
/// Customize › Change Icon writes it), which keeps it. Reads the `desktop.ini` of each folder
/// Windows would read one of: a background thread's work.
fn own_folders(layout: &DeskLayout) -> HashSet<String> {
    use std::os::windows::fs::MetadataExt as _;
    if !shell_desk::windows_10() {
        return HashSet::new();
    }
    layout
        .items
        .iter()
        .filter(|item| items::plain_folder(item))
        .filter(|item| {
            let path = Path::new(&item.parsing);
            std::fs::metadata(path).map_or(true, |meta| {
                !crate::localized::has_own_icon(path, meta.file_attributes())
            })
        })
        .map(|item| item.parsing.clone())
        .collect()
}

/// On Windows 10, `layout`'s shortcuts to folders that show the folder's own icon (the older
/// look): drawn as Prostor's folder with the shortcut's arrow. Reads each one: a background
/// thread's work.
fn folder_links(layout: &DeskLayout) -> HashSet<String> {
    if !shell_desk::windows_10() {
        return HashSet::new();
    }
    layout
        .items
        .iter()
        .filter(|item| {
            Path::new(&item.parsing)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        })
        .filter(|item| shell_desk::plain_folder_shortcut(Path::new(&item.parsing)))
        .map(|item| item.parsing.clone())
        .collect()
}

/// The kind Prostor draws `item` as instead of Windows' icon ([`own_types`]); not a picture, a
/// video or a PDF, which show their own picture.
fn own_kind(
    item: &shell_desk::DeskItem,
    own: &HashSet<String>,
) -> Option<arke_core::filetype::FileKind> {
    use arke_core::filetype::{FileKind, kind_for_extension};
    if item.kind != shell_desk::ItemKind::Other {
        return None;
    }
    let ext = file_type(item)?;
    if !own.contains(&ext) {
        return None;
    }
    let kind = kind_for_extension(&ext);
    (!matches!(kind, FileKind::Image | FileKind::Video | FileKind::Pdf)).then_some(kind)
}

/// Where the shell's desktop items are now (parsing name, top left corner in the view's
/// physical pixels): taken right before the taskbars swap, for [`put_items_back`]. `None` when
/// the shell's desktop can't be read.
pub(crate) fn items_now() -> Option<Vec<(String, (i32, i32))>> {
    let layout = shell_desk::layout()?;
    Some(
        layout
            .items
            .into_iter()
            .map(|i| (i.parsing, i.at))
            .collect(),
    )
}

/// How long after Prostor's taskbar took its strip at the start the shell's desktop is watched for
/// icons it moves: Windows lays the whole desktop out again after the work area changed, now and
/// then seconds later, after a first look found every icon in place.
pub(crate) const ITEMS_WATCH: Duration = Duration::from_secs(12);

/// Icons were put back in the shell's view ([`put_items_back`], another thread): the desktop reads
/// its layout again, else it goes on drawing, and keeping in its cache, where the shell had moved
/// them, until F5.
static PUT_BACK: LazyLock<(flume::Sender<()>, flume::Receiver<()>)> =
    LazyLock::new(flume::unbounded);

/// [`put_items_back`] is watching: the desktop doesn't write its cache meanwhile, which would keep
/// a layout the shell made of its own as where the icons are.
static SETTLING: AtomicBool = AtomicBool::new(false);

/// Icons were moved by hand on the desktop while [`put_items_back`] watches: it stops, so it
/// doesn't move them back.
static MOVED_BY_HAND: AtomicBool = AtomicBool::new(false);

/// The user moved icons on the desktop (dragged them, let files go on it).
pub(crate) fn note_moved_by_hand() {
    MOVED_BY_HAND.store(true, Ordering::Relaxed);
}

/// Where the shell's desktop items are now, unless the shell laid most of them out again since
/// the desktop last saw them (its cache): then where it saw them. On some PCs Windows lays every
/// icon out again, in columns, when the work area changes: Prostor ended without putting them back
/// (Task Manager, a crash) leaves such a layout, and so may Windows' taskbar given back at the
/// start. For the start only: at the quit the icons are where they are.
pub(crate) fn items_as_last_seen() -> Option<Vec<(String, (i32, i32))>> {
    let now = shell_desk::layout()?;
    let live: Vec<(String, (i32, i32))> = now
        .items
        .iter()
        .map(|i| (i.parsing.clone(), i.at))
        .collect();
    let Some(kept) = cache::path().and_then(|p| cache::read_layout(&p)) else {
        return Some(live);
    };
    if kept.spacing != now.spacing {
        return Some(live);
    }
    let slack = (now.spacing.0 / 4).max(4).max(now.spacing.1 / 4);
    let mut common = 0;
    let mut moved = 0;
    let seen: Vec<(String, (i32, i32))> = live
        .iter()
        .map(|(parsing, at)| {
            let was = kept
                .items
                .iter()
                .find(|k| &k.parsing == parsing)
                .map(|k| k.at);
            if let Some(was) = was {
                common += 1;
                if (was.0 - at.0).abs().max((was.1 - at.1).abs()) > slack {
                    moved += 1;
                }
            }
            (parsing.clone(), was.unwrap_or(*at))
        })
        .collect();
    if common >= 4 && moved * 2 > common {
        log::info!(
            "desktop: {moved} of {common} icons moved since Prostor last saw them (laid out \
             again by Windows): put back where it saw them"
        );
        Some(seen)
    } else {
        Some(live)
    }
}

/// After the taskbars swapped: the shell's desktop items the change of the work area moved go
/// back where they were right before (`before`, from [`items_now`]). Blocks for a moment while
/// the shell lays its desktop out again: a background thread's work, or the quit's. With `watch`,
/// the desktop is looked at for that long, every icon the shell moves put back each time (a hand
/// moving icons meanwhile ends it); without, up to three looks until one finds them in place.
pub(crate) fn put_items_back(before: &[(String, (i32, i32))], watch: Duration) {
    // Once the work area holds still (a taskbar coming back takes a moment to keep its strip,
    // and the shell moves icons each time it changes): put back before that, they would be
    // moved again.
    SETTLING.store(true, Ordering::Relaxed);
    MOVED_BY_HAND.store(false, Ordering::Relaxed);
    let work = steady_work_areas();
    log::info!("desktop: work areas now {work:?}");
    let until = Instant::now() + watch;
    let mut put = false;
    for look in 0.. {
        std::thread::sleep(ITEMS_SETTLE);
        if MOVED_BY_HAND.load(Ordering::Relaxed) {
            log::info!("desktop: icons moved by hand; the shell's moves aren't watched further");
            break;
        }
        let Some(now) = shell_desk::layout() else {
            break;
        };
        // The shell sets an icon on its own grid, a few pixels off the point asked when it is
        // aligning them: within a quarter of a cell the icon is in its place. Asked again it would
        // only be set the same way, a pass of seconds each time.
        let slack = (now.spacing.0 / 4).max(4).max(now.spacing.1 / 4);
        let mut worst = 0;
        let moved: Vec<(String, (i32, i32))> = before
            .iter()
            .filter(|(parsing, at)| {
                now.items
                    .iter()
                    .filter(|item| &item.parsing == parsing)
                    .any(|item| {
                        let off = (item.at.0 - at.0).abs().max((item.at.1 - at.1).abs());
                        worst = worst.max(off);
                        off > slack
                    })
            })
            .cloned()
            .collect();
        if !moved.is_empty() {
            log::info!(
                "desktop: {} icons put back where they were (up to {worst} px off, {slack} px is \
                 in place)",
                moved.len()
            );
            shell_desk::place_items(&moved);
            put = true;
            let _ = PUT_BACK.0.send(());
        }
        let watching = Instant::now() < until;
        if !watching && (moved.is_empty() || look >= 2) {
            break;
        }
    }
    SETTLING.store(false, Ordering::Relaxed);
    if put {
        // Read once more now that the cache may be written: where the icons are, as put back.
        let _ = PUT_BACK.0.send(());
    }
}

/// When the layout is read again after Prostor's taskbar moved to another edge (each pause after
/// the one before): once its strip is there, and once more for the shell's own moves after.
const BAR_MOVE_READS: [Duration; 2] = [Duration::from_millis(1500), Duration::from_millis(2500)];

/// When the layout is read again after the desktop started (each pause after the one before): a
/// change made while it was starting told nothing, and the shell's view takes a moment to show it.
const START_READS: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(7)];

/// How long [`steady_work_areas`] waits at most, and how long the work areas must hold still.
const WORK_AREA_WAIT: Duration = Duration::from_millis(2500);
const WORK_AREA_STILL: Duration = Duration::from_millis(700);

/// The screens' work areas once they held still for [`WORK_AREA_STILL`] (or after
/// [`WORK_AREA_WAIT`]).
fn steady_work_areas() -> Vec<(i32, i32, i32, i32)> {
    let areas = || {
        shell_desk::screens()
            .into_iter()
            .map(|s| s.work)
            .collect::<Vec<_>>()
    };
    let started = Instant::now();
    let mut last = areas();
    let mut still_since = Instant::now();
    while started.elapsed() < WORK_AREA_WAIT {
        std::thread::sleep(Duration::from_millis(150));
        let now = areas();
        if now != last {
            last = now;
            still_since = Instant::now();
        } else if still_since.elapsed() >= WORK_AREA_STILL {
            break;
        }
    }
    last
}

/// The user's own folder (the desktop's item with the account's name).
const USER_FILES: &str = "::{59031A47-3F72-44A7-89C5-5595FE6B30EE}";

/// What Prostor shows for the desktop's item `parsing` (of the kind `kind`), if it shows it: a
/// folder or a shortcut to one, This PC, the Recycle Bin, the user's own folder. Files, programs,
/// Control Panel, the network and other shell places are `None`: the shell opens them. A
/// shortcut is read for its target (a background thread's work).
fn prostor_target(parsing: &str, kind: shell_desk::ItemKind) -> Option<Target> {
    use arke_core::takeover::{Route, route_argument};
    use shell_desk::ItemKind;
    let route = |text: &str| match route_argument(text) {
        Route::Arke(target) => Some(target),
        Route::Explorer(_) => None,
    };
    match kind {
        ItemKind::RecycleBin => Some(Target::RecycleBin),
        ItemKind::Folder => route(parsing),
        _ if parsing.eq_ignore_ascii_case(USER_FILES) => {
            std::env::var_os("USERPROFILE").map(|home| Target::Folder(PathBuf::from(home)))
        }
        _ if parsing.starts_with("::") => route(parsing),
        _ if Path::new(parsing)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) =>
        {
            let target = shell_desk::shortcut_target(Path::new(parsing))?;
            target
                .is_dir()
                .then(|| route(&target.to_string_lossy()))
                .flatten()
        }
        // An archive opens as a folder in Prostor's explorer, as it does there
        // (`docs/fork/ARCHIVES.md`).
        _ => arke_core::archive::browse::folder_of(Path::new(parsing)).map(Target::Folder),
    }
}

/// Asks the resident Prostor to show the picture at `path` in its viewer, stepping through
/// `pictures`; whether it took it (else Windows opens it).
fn open_photo_in_prostor(path: &Path, pictures: &[PathBuf]) -> bool {
    use crate::instance::{CLIENT_TIMEOUT, Request, SendOutcome, send};
    let request = Request::Photo {
        path: path.to_path_buf(),
        order: pictures.to_vec(),
    };
    send(&request, CLIENT_TIMEOUT) == SendOutcome::Delivered
}

/// Asks the resident Prostor to show `target`; whether it took it.
fn open_in_prostor(target: Target) -> bool {
    use crate::instance::{CLIENT_TIMEOUT, OpenRequest, Page, Request, SendOutcome, send};
    let (path, page) = match target {
        Target::Folder(path) => (Some(path), None),
        Target::Home => (None, Some(Page::Home)),
        Target::RecycleBin => (None, Some(Page::RecycleBin)),
    };
    let launched_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let request = Request::Open(OpenRequest {
        path,
        bench: None,
        bench_out: None,
        launched_unix_ms,
        // A page asked for by name opens that page (`open_request::open_page`); a plain one is
        // older versions' Win+E.
        new_window: page.is_some(),
        page,
        from_handler: false,
    });
    let outcome = send(&request, CLIENT_TIMEOUT);
    if outcome != SendOutcome::Delivered {
        log::warn!("desktop: Prostor didn't take a folder ({outcome:?}); the shell opens it");
    }
    outcome == SendOutcome::Delivered
}

/// How often the settings file is looked at for a changed look (Arke's other processes write it).
const SETTINGS_CHECK: Duration = Duration::from_secs(2);

/// The look Arke's settings give (light or dark, accent, font...), read from its settings file,
/// which this process only reads, and again whenever the file changed.
fn follow_look(cx: &mut App) {
    let path = crate::settings::default_path();
    let stamp = |path: Option<&Path>| {
        path.and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
    };
    take_look(path.as_deref().and_then(crate::settings::read_only), cx);
    let mut seen = stamp(path.as_deref());
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(SETTINGS_CHECK).await;
            let now = stamp(path.as_deref());
            if now == seen {
                continue;
            }
            seen = now;
            let file = path.clone();
            let read = cx
                .background_executor()
                .spawn(async move { file.as_deref().and_then(crate::settings::read_only) })
                .await;
            cx.update(|cx| take_look(read, cx));
        }
    })
    .detach();
}

/// Takes the settings `read` (kept as they were when `None`) and applies their look; Windows' own
/// mode decides "System".
fn take_look(read: Option<crate::settings::Settings>, cx: &mut App) {
    let store = crate::settings::SettingsStore::global(cx);
    if let Some(settings) = read {
        store.update(cx, |store, cx| {
            store.settings = settings;
            store.loaded = true;
            cx.notify();
        });
    }
    let look = store.read(cx).settings.clone();
    crate::workspace::apply_look(&look, cx);
    let dark = crate::workspace::dark_mode(&look, false);
    if dark != theme::is_dark() {
        theme::set_dark(dark);
    }
}

/// How long the desktop waits for the shell's desktop view (after a sign-in, or Explorer
/// starting again).
const VIEW_WAIT: Duration = Duration::from_secs(60);

/// The shell's desktop view, waiting up to [`VIEW_WAIT`] for it.
fn wait_for_view() -> Option<WindowRef> {
    let until = Instant::now() + VIEW_WAIT;
    loop {
        if let Some(view) = shell_desk::desk_view() {
            return Some(view);
        }
        if Instant::now() > until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The desktop's window now (it is made again when Explorer starts again).
type Current = Rc<RefCell<Option<(gpui::AnyWindowHandle, WeakEntity<Desk>)>>>;

/// Follows what changes the desktop (`platform::desk::watch`), a short burst at a time: items,
/// the wallpaper and the screens go to the desktop (when `desktop` is drawn); Explorer starting
/// again (or the window gone with the old desktop view) opens the desktop again in the new view.
/// The screens, Explorer starting again, Windows' look and its clock go to the taskbars.
fn follow_changes(current: Current, desktop: bool, bars: Option<taskbar::Shared>, cx: &mut App) {
    // Icons put back in the shell's view: the desktop draws them where they are again.
    if desktop {
        let current = Rc::clone(&current);
        cx.spawn(async move |cx| {
            while PUT_BACK.1.recv_async().await.is_ok() {
                cx.background_executor().timer(CHANGE_PAUSE).await;
                let desk = current.borrow().as_ref().map(|(_, d)| d.clone());
                if let Some(desk) = desk {
                    let _ = desk.update(cx, Desk::reload);
                }
            }
        })
        .detach();
    }
    let changes = shell_desk::watch();
    cx.spawn(async move |cx| {
        while let Ok(first) = changes.recv_async().await {
            cx.background_executor().timer(CHANGE_PAUSE).await;
            let mut batch = vec![first];
            batch.extend(changes.try_iter());
            if batch.contains(&DeskChange::Look) {
                cx.update(|cx| take_look(None, cx));
            }
            if let Some(bars) = &bars {
                cx.update(|cx| taskbar::changed(bars, &batch, cx));
            }
            if !desktop {
                continue;
            }
            let desk = current.borrow().clone();
            let alive = desk.as_ref().is_some_and(|(_, d)| d.upgrade().is_some());
            if batch.contains(&DeskChange::ShellRestarted) || !alive {
                if let Some((window, _)) = desk {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
                let view = cx
                    .background_executor()
                    .spawn(async { wait_for_view() })
                    .await;
                // Not when another wait (the one after a slow logon) opened it meanwhile.
                let opened = current
                    .borrow()
                    .as_ref()
                    .is_some_and(|(_, d)| d.upgrade().is_some());
                if let Some(view) = view
                    && !opened
                {
                    let current = Rc::clone(&current);
                    cx.update(|cx| open(view, &current, cx));
                }
                continue;
            }
            if let Some((_, desk)) = desk {
                let _ = desk.update(cx, |desk, cx| desk.changed(&batch, cx));
            }
        }
    })
    .detach();
}

/// How many times in a row a failed read of the shell's layout is tried again, and after how
/// long: two minutes of a shell still starting.
const READ_TRIES: u32 = 60;
const READ_AGAIN: Duration = Duration::from_secs(2);

/// When each screen's picture file of `wallpaper` was last written (`None`: no picture, or not
/// read). A background thread's work.
fn picture_stamps(wallpaper: &Wallpaper) -> Vec<Option<std::time::SystemTime>> {
    wallpaper
        .screens
        .iter()
        .map(|screen| {
            screen
                .picture
                .as_ref()
                .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        })
        .collect()
}

/// When the shell's layout is read again while it lacks an item of the desktop folders
/// ([`unlisted`]): the shell hears of a new file on its own, a moment after the notice the desktop
/// read at (in a slow virtual machine the file showed only with the next change, up to half a
/// minute later).
// Each read takes the shell's desktop thread a moment (half a second in the test machine), and
// that thread holds the desktop's input too: fewer and fewer reads, not a steady poll. Items that
// came show meanwhile all the same ([`Came`]).
const LAG_READS: [Duration; 6] = [
    Duration::from_millis(300),
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(6),
    Duration::from_secs(12),
    Duration::from_secs(24),
];

/// What the desktop folders hold against the shell's layout ([`unlisted`]).
struct Holds {
    /// Items there that the layout doesn't list yet (their paths; a hidden one doesn't count, the
    /// shell hiding it).
    missing: Vec<String>,
    /// Every item there (paths in lowercase).
    all: HashSet<String>,
    /// Items the layout lists that aren't there any more (deleted, renamed, moved away; the shell
    /// still shows them for a moment): their paths in lowercase. Only of folders that were read.
    gone: HashSet<String>,
}

/// What the desktop folders hold against the items `listed` (their parsing names: the shell's
/// layout, or what the desktop shows). A background thread's work.
fn unlisted<'a>(listed: impl Iterator<Item = &'a str>, folders: &[PathBuf]) -> Holds {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    let listed: HashSet<String> = listed.map(str::to_lowercase).collect();
    let mut holds = Holds {
        missing: Vec::new(),
        all: HashSet::new(),
        gone: HashSet::new(),
    };
    let mut read: Vec<String> = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        read.push(folder.to_string_lossy().to_lowercase());
        for entry in entries.flatten() {
            let path = entry.path().to_string_lossy().into_owned();
            let lower = path.to_lowercase();
            let hidden = entry
                .metadata()
                .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0);
            if !hidden && !listed.contains(&lower) {
                holds.missing.push(path);
            }
            holds.all.insert(lower);
        }
    }
    holds.gone = listed
        .into_iter()
        .filter(|parsing| {
            Path::new(parsing)
                .parent()
                .is_some_and(|p| read.contains(&p.to_string_lossy().into_owned()))
                && !holds.all.contains(parsing)
        })
        .collect();
    holds
}

/// The items of `missing` (paths the shell doesn't list) shown before it lists them, as it will
/// list them: all but those `held` back. Before the first read, none: what the shell lacks then
/// it is still listing (a logon), and its icons would jump. A background thread's work.
fn fresh_items(missing: &[String], held: Option<&HashSet<String>>) -> Vec<shell_desk::DeskItem> {
    let Some(held) = held else {
        return Vec::new();
    };
    missing
        .iter()
        .filter(|path| !held.contains(&path.to_lowercase()))
        .take(FRESH_SHOWN)
        .filter_map(|path| shell_desk::item_at(path, (0, 0)))
        .collect()
}

/// The items held back from now on ([`fresh_items`]): at the first read, all the shell lacks;
/// after, those of them it still lacks (one it lists once is held back no more).
fn still_held(missing: &[String], held: Option<HashSet<String>>) -> HashSet<String> {
    let missing = missing.iter().map(|p| p.to_lowercase());
    match held {
        None => missing.collect(),
        Some(held) => missing.filter(|p| held.contains(p)).collect(),
    }
}

/// What the shell's layout doesn't show yet of the desktop folders: items there it doesn't list
/// ([`fresh_items`]), and items gone ([`Holds::gone`]).
struct Came {
    fresh: Vec<shell_desk::DeskItem>,
    gone: HashSet<String>,
}

/// The most items that came at once shown before the shell lists them (a paste of hundreds waits
/// for the shell).
const FRESH_SHOWN: usize = 64;

/// How long changes are gathered before the desktop acts on them (a copy of many files is one
/// read of the desktop).
const CHANGE_PAUSE: Duration = Duration::from_millis(150);

/// Opens the desktop's window and lays it into the shell's desktop view `view`.
fn open(view: WindowRef, current: &Current, cx: &mut App) {
    let (width, height) = shell_desk::client_size(view).unwrap_or((1280, 720));
    let options = WindowOptions {
        // Laid out again in the view's pixels once it is in the view (`embed`).
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width as f32), px(height as f32)),
        })),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        let me = crate::shell::window_ref(window);
        if let Some(me) = me {
            shell_desk::embed(me, view);
        }
        let scale = window.scale_factor();
        cx.new(|cx| Desk::new(view, me, scale, cx))
    });
    match opened {
        Ok(handle) => {
            let desk = handle.update(cx, |_, _, cx| cx.entity().downgrade()).ok();
            *current.borrow_mut() = desk.map(|desk| (handle.into(), desk));
        }
        Err(err) => {
            log::error!("desktop: the window didn't open: {err}");
            cx.quit();
        }
    }
}

/// How things are shown: as Windows draws them, and what the fork's checks ask for.
#[derive(Clone, Copy, Debug, Default)]
struct Shown {
    /// Windows draws the marquee translucent (else a dotted outline), as read at the start.
    translucent_marquee: bool,
    /// `ARKE_DESK_DEBUG`: what the shell reported, drawn in a corner (for the screenshots the
    /// fork's checks take on Windows).
    diagnostics: bool,
    /// The Recycle Bin holds something, as Windows' own desktop shows it: read with the layout.
    bin_full: bool,
}

/// A marquee being drawn from the desktop's empty space.
struct Marquee {
    from: Point<Pixels>,
    to: Point<Pixels>,
    /// What was selected when it started (kept, or flipped with Ctrl).
    base: HashSet<String>,
    toggle: bool,
}

impl Marquee {
    fn area(&self) -> Bounds<Pixels> {
        Bounds::from_corners(
            point(self.from.x.min(self.to.x), self.from.y.min(self.to.y)),
            point(self.from.x.max(self.to.x), self.from.y.max(self.to.y)),
        )
    }
}

/// The wallpaper as the desktop draws it, for the overview of the windows
/// (`taskbar/overview.rs`), which lays it under the windows' pictures.
#[derive(Clone, Default)]
pub(super) struct DeskPicture {
    pub(super) wallpaper: Wallpaper,
    pub(super) natural: Vec<Option<(u32, u32)>>,
    pub(super) scaled: Vec<Option<Arc<RenderImage>>>,
}

impl gpui::Global for DeskPicture {}

/// The desktop's window: wallpaper and items.
struct Desk {
    /// Windows' menus, file operations and Properties, as Arke uses them.
    shell: Arc<dyn crate::shell::Shell>,
    /// The shell's View and Sort by settings, as last read.
    view_state: Option<shell_desk::ViewState>,
    /// The open context menu.
    menu: Option<menu::Menu>,
    /// The item being renamed.
    renaming: Option<rename::Renaming>,
    /// The desktop takes the keys back on its next frame (the box that had them went).
    refocus: bool,
    /// Reads of the shell's layout in a row that found nothing.
    failed_reads: u32,
    /// Reads again in a row because the shell's layout lacked an item the desktop folders hold
    /// ([`unlisted`]).
    lag_reads: usize,
    /// Items of the desktop folders the shell doesn't list that the desktop doesn't show before
    /// it does: those it lacked at the first read (paths in lowercase; [`fresh_items`]). Any other
    /// it doesn't list shows at once (`desk/create.rs`). `None` before the first read.
    held_back: Option<HashSet<String>>,
    /// The look at the desktop folders under way ([`Self::look_at_folders`]).
    looking: Option<gpui::Task<()>>,
    /// The screens changed: the shell's layout isn't read until then (`changed`).
    hold_layout_until: Option<Instant>,
    /// The layout last read with each set of screens, so screens coming back (a monitor woken)
    /// show their icons where they were at once, and the shell is waited for until it has put
    /// them back there (`changed`).
    layouts_by_screens: HashMap<ScreensKey, DeskLayout>,
    /// The screens the desktop is laid out for now.
    screens_key: ScreensKey,
    /// How many times the screens changed, so only the latest change's reads end the hold.
    screens_changes: u32,
    /// Where the left button went down on an item, for a drag's move.
    press_at: Option<Point<Pixels>>,
    /// A drag of the desktop's items is with Windows drag and drop now (over another program).
    handed_out: bool,
    /// The shell's desktop view this window lies in, and this window.
    view: WindowRef,
    me: Option<WindowRef>,
    /// Where items that take drops are, as last told to the drop target (`platform::desk::drop`).
    drop_spots: Vec<((i32, i32, i32, i32), String)>,
    layout: DeskLayout,
    wallpaper: Wallpaper,
    /// When each screen's picture file was last written, as read with [`Self::wallpaper`]: a
    /// slideshow puts its next picture in the same file.
    wallpaper_stamps: Vec<Option<std::time::SystemTime>>,
    /// Each screen's picture size (physical pixels), for the placings that draw it at its own
    /// size (Center, Tile); in the order of `wallpaper.screens`.
    picture_sizes: Vec<Option<(u32, u32)>>,
    /// Files from another program let go on the empty desktop whose items haven't come yet: they
    /// stand where they were let go once they come (`place_landing`). With the items there before
    /// (lowercase parsing names), which aren't theirs even when named alike.
    landing: Option<(shell_desk::Landing, HashSet<String>)>,
    /// Each screen's picture made only as big as it is drawn (`wallpaper::scaled_pictures`).
    pictures: Vec<Option<Arc<RenderImage>>>,
    /// Making them.
    making_pictures: Option<gpui::Task<()>>,
    /// The wallpaper being read after a change (a newer read replaces it).
    reading_wallpaper: Option<gpui::Task<()>>,
    /// The items' icons by parsing name; missing until read.
    icons: HashMap<String, Arc<RenderImage>>,
    /// The icons' pixels and their files' modified times, for the cache (`desk/cache.rs`).
    kept_icons: HashMap<String, cache::KeptIcon>,
    /// Writing the cache, a moment after the last change.
    save: Option<gpui::Task<()>>,
    /// Reading the shell's layout again.
    reading: Option<gpui::Task<()>>,
    /// The icons' side in physical pixels they were read at.
    icon_px: u32,
    /// Physical pixels per logical one, as last drawn.
    scale: f32,
    /// Where the view's client area starts on the virtual screen (physical pixels).
    origin: (i32, i32),
    focus: FocusHandle,
    pick: Pick,
    /// Keys were used since the last click: the keyboard's ring shows.
    keys_used: bool,
    /// A press on an item that was selected: its release selects it alone, unless it dragged.
    release_selects: Option<String>,
    /// A press on the name of the item that alone was selected, with the desktop's keyboard
    /// already here: its release, if nothing moved, waits for a second click and else renames
    /// it (File Explorer's slow second click).
    rename_press: Option<String>,
    /// That wait.
    rename_wait: Option<gpui::Task<()>>,
    /// What Ctrl+Z and Ctrl+Y undo and redo (`desk/history.rs`).
    history: history::History,
    /// The file types under New (`desk/create.rs`), once read; since when they are being read.
    new_kinds: Option<create::NewKinds>,
    new_kinds_since: Option<Instant>,
    /// A new item made here, renamed once it is on the desktop: its path in lowercase, and when.
    rename_new: Option<(String, Instant)>,
    /// The item to rename on the next frame (it came).
    rename_soon: Option<String>,
    /// Items made here that the shell's view doesn't list yet, shown meanwhile (`desk/create.rs`).
    coming: Vec<create::Coming>,
    /// Keys typed while a new item is being made, for its name (`desk/create.rs`).
    new_keys: Option<create::NewKeys>,
    /// When Ctrl+mouse wheel last changed the icons' size.
    wheel_at: Option<Instant>,
    marquee: Option<Marquee>,
    /// How Windows wants things shown, and the diagnostics.
    shown: Shown,
    /// Items the pointer just left, whose highlight still fades: (parsing name, serial, when).
    hover_trail: Vec<(String, u64, Instant)>,
    hover_serial: u64,
    /// Letters typed to find an item, and when the last one came.
    typed: (String, Option<Instant>),
    /// While this window has the keyboard: what notices when it goes to another window.
    keyboard_watch: Option<gpui::Task<()>>,
    /// Passes the keyboard on from the shell's icon list (under this window) to this window.
    keeper: Option<shell_desk::KeyboardKeeper>,
    /// Keys that reached the desktop, for the diagnostics.
    keys_seen: u32,
    /// Extensions of the desktop's files whose icon is Windows' own, drawn in Prostor's (Windows
    /// 11's) look on Windows 10 ([`own_types`]); read with the layout.
    own_types: HashSet<String>,
    /// Shortcuts drawn as Prostor's folder with the shortcut's arrow ([`folder_links`]).
    folder_links: HashSet<String>,
    /// Folders drawn as Prostor's folder ([`own_folders`]).
    own_folders: HashSet<String>,
}

impl Desk {
    fn new(view: WindowRef, me: Option<WindowRef>, scale: f32, cx: &mut Context<Self>) -> Self {
        // What the desktop showed last time, at once (one read), when its icons are of this size;
        // the shell is asked again right after. Without it, the shell is asked now.
        let kept = cache::path()
            .and_then(|p| cache::read(&p))
            .filter(|k| icon_px_of(&k.layout, scale) == k.icon_px);
        let (layout, kept_icons) = match kept {
            Some(kept) => (kept.layout, kept.icons),
            None => (shell_desk::layout().unwrap_or_default(), HashMap::new()),
        };
        let icons = kept_icons
            .iter()
            .filter_map(|(name, icon)| {
                crate::media::to_render_image(icon.pixels.clone()).map(|i| (name.clone(), i))
            })
            .collect();
        let wallpaper = shell_desk::wallpaper().unwrap_or_default();
        let wallpaper_stamps = picture_stamps(&wallpaper);
        let origin = shell_desk::client_origin(view).unwrap_or((0, 0));
        let icon_px = icon_px_of(&layout, scale);
        let mut this = Self {
            kept_icons,
            save: None,
            reading: None,
            scale,
            view,
            me,
            drop_spots: Vec::new(),
            picture_sizes: vec![None; wallpaper.screens.len()],
            pictures: Vec::new(),
            making_pictures: None,
            reading_wallpaper: None,
            landing: None,
            icons,
            icon_px,
            layout,
            wallpaper,
            wallpaper_stamps,
            origin,
            focus: cx.focus_handle(),
            pick: Pick::default(),
            keys_used: false,
            release_selects: None,
            rename_press: None,
            rename_wait: None,
            history: history::History::default(),
            new_kinds: None,
            new_kinds_since: None,
            rename_new: None,
            rename_soon: None,
            coming: Vec::new(),
            new_keys: None,
            held_back: None,
            looking: None,
            wheel_at: None,
            marquee: None,
            shown: Shown {
                translucent_marquee: shell_desk::translucent_marquee(),
                diagnostics: std::env::var_os("ARKE_DESK_DEBUG").is_some(),
                bin_full: shell_desk::recycle_bin_looks_full(),
            },
            hover_trail: Vec::new(),
            hover_serial: 0,
            typed: (String::new(), None),
            keyboard_watch: None,
            shell: Arc::new(crate::platform::SystemShell),
            view_state: shell_desk::view_state(),
            menu: None,
            renaming: None,
            refocus: false,
            failed_reads: 0,
            lag_reads: 0,
            hold_layout_until: None,
            layouts_by_screens: HashMap::new(),
            screens_key: screens_key(),
            screens_changes: 0,
            press_at: None,
            handed_out: false,
            keeper: me.and_then(|me| shell_desk::keep_keyboard(me, view)),
            keys_seen: 0,
            own_types: HashSet::new(),
            folder_links: HashSet::new(),
            own_folders: HashSet::new(),
        };
        this.reload(cx);
        // A change made while it was starting (an update's installer ending, files coming in at
        // logon) came before it listened: read again a little later.
        Self::read_again_after(&START_READS, cx);
        Self::follow_taskbar_edge(cx);
        // The types under New, read ahead so the first menu lists them.
        this.read_new_types(cx);
        this.read_picture_sizes(cx);
        this.make_pictures(cx);
        // GPUI may still place and show the window as a top-level one after building it; lay it
        // back into the view once that is done.
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            if let Some(me) = me {
                shell_desk::embed(me, view);
            }
        })
        .detach();
        this
    }

    /// The items' parsing names in the view's order.
    fn order(&self) -> Vec<&str> {
        self.layout
            .items
            .iter()
            .map(|i| i.parsing.as_str())
            .collect()
    }

    /// Reads the icons not read yet (and those in `again`), on a thread of its own at background priority (CPU, disk,
    /// memory: on a hard disk the desktop's icons wait for what the user is doing), with each
    /// file's modified time for the cache; then the cache is written.
    fn read_icons(
        &self,
        stamps: HashMap<String, u64>,
        again: &HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        let side = self.icon_px;
        let wanted: Vec<(String, u64)> = self
            .layout
            .items
            .iter()
            .filter(|i| !self.icons.contains_key(&i.parsing) || again.contains(&i.parsing))
            .map(|i| {
                (
                    i.parsing.clone(),
                    stamps.get(&i.parsing).copied().unwrap_or(0),
                )
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let (tx, rx) = flume::bounded(1);
        let shell = Arc::clone(&self.shell);
        crate::platform::spawn_thread("desk-icons", move || {
            if let Err(err) = crate::platform::sys::set_thread_background_priority() {
                log::debug!("desktop icons: background priority refused: {err}");
            }
            let read: Vec<(String, cache::KeptIcon)> = wanted
                .into_iter()
                .filter_map(|(parsing, stamp)| {
                    let path = Path::new(&parsing);
                    let pixels = content_thumbnail(&*shell, path, side)
                        .or_else(|| shell_desk::file_icon(path, side))?;
                    Some((parsing, cache::KeptIcon { stamp, pixels }))
                })
                .collect();
            let _ = tx.send(read);
        });
        cx.spawn(async move |this, cx| {
            let Ok(read) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // Read at a size the icons are no longer drawn at (View › Large icons came
                // meanwhile): the read at the new size brings them.
                if this.icon_px != side {
                    return;
                }
                for (name, icon) in read {
                    if let Some(image) = crate::media::to_render_image(icon.pixels.clone()) {
                        this.icons.insert(name.clone(), image);
                    }
                    this.kept_icons.insert(name, icon);
                }
                this.save_soon(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Writes the cache a moment after the last change, off the UI thread.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_PAUSE).await;
            // Not a layout the shell made of its own while icons are being put back.
            while SETTLING.load(Ordering::Relaxed) {
                cx.background_executor().timer(SAVE_PAUSE).await;
            }
            let Ok(Some((path, kept))) = this.update(cx, |this, _| {
                cache::path().map(|path| {
                    let kept = cache::Kept {
                        icon_px: this.icon_px,
                        layout: this.layout.clone(),
                        icons: this.kept_icons.clone(),
                    };
                    (path, kept)
                })
            }) else {
                return;
            };
            let written = cx
                .background_executor()
                .spawn(async move { cache::write(&path, &kept) })
                .await;
            if let Err(err) = written {
                log::debug!("desktop: cache not written: {err}");
            }
        }));
    }

    /// The wallpaper as drawn now, for the overview of the windows.
    fn share_picture(&self, cx: &mut App) {
        cx.set_global(DeskPicture {
            wallpaper: self.wallpaper.clone(),
            natural: self.picture_sizes.clone(),
            scaled: self.pictures.clone(),
        });
    }

    /// Makes the wallpaper's pictures only as big as they are drawn, off the UI thread (a newer
    /// wallpaper replaces the one being made).
    fn make_pictures(&mut self, cx: &mut Context<Self>) {
        let wallpaper = self.wallpaper.clone();
        let made = cx
            .background_executor()
            .spawn(async move { wallpaper::scaled_pictures(&wallpaper) });
        self.making_pictures = Some(cx.spawn(async move |this, cx| {
            let pictures = made.await;
            let _ = this.update(cx, |this, cx| {
                this.pictures = pictures;
                this.making_pictures = None;
                this.share_picture(cx);
                cx.notify();
            });
        }));
    }

    /// Reads the pictures' sizes off the UI thread, for Center and Tile.
    fn read_picture_sizes(&self, cx: &mut Context<Self>) {
        if !matches!(
            self.wallpaper.fit,
            WallpaperFit::Center | WallpaperFit::Tile
        ) {
            return;
        }
        let pictures: Vec<Option<PathBuf>> = self
            .wallpaper
            .screens
            .iter()
            .map(|s| s.picture.clone())
            .collect();
        let read = cx.background_executor().spawn(async move {
            pictures
                .into_iter()
                .map(|p| p.and_then(|p| image::image_dimensions(p).ok()))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let sizes = read.await;
            let _ = this.update(cx, |this, cx| {
                this.picture_sizes = sizes;
                this.share_picture(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// What changed on the desktop (a burst of changes): the items are read again, the wallpaper,
    /// and for the screens the window's size and place in the view too.
    fn changed(&mut self, changes: &[DeskChange], cx: &mut Context<Self>) {
        if changes.contains(&DeskChange::Screens) {
            self.screens_changed(cx);
        }
        if changes
            .iter()
            .any(|c| matches!(c, DeskChange::Wallpaper | DeskChange::Screens))
        {
            // Asked of Explorer off the UI thread: Explorer busy laying the icons out after a
            // monitor woke kept the desktop (and the taskbars) still for up to 14 s, drawn at the
            // old screens' size, while the call waited.
            let read = cx.background_executor().spawn(async {
                let wallpaper = shell_desk::wallpaper().unwrap_or_default();
                let stamps = picture_stamps(&wallpaper);
                (wallpaper, stamps)
            });
            self.reading_wallpaper = Some(cx.spawn(async move |this, cx| {
                let (wallpaper, stamps) = read.await;
                let _ = this.update(cx, |this, cx| this.take_wallpaper(wallpaper, stamps, cx));
            }));
        }
        if changes
            .iter()
            .any(|c| matches!(c, DeskChange::Items | DeskChange::Screens))
        {
            // A change of its own: the reads while the shell lags start over (a file the shell
            // never shows mustn't use them up for good).
            self.lag_reads = 0;
            self.look_at_folders(cx);
            self.reload(cx);
        }
        cx.notify();
    }

    /// The wallpaper as Windows has it now (`changed`).
    fn take_wallpaper(
        &mut self,
        wallpaper: Wallpaper,
        stamps: Vec<Option<std::time::SystemTime>>,
        cx: &mut Context<Self>,
    ) {
        self.reading_wallpaper = None;
        // The same pictures, unchanged (the settings it is read on change for other reasons
        // too): nothing is scaled again.
        if wallpaper == self.wallpaper
            && stamps == self.wallpaper_stamps
            && !self.pictures.is_empty()
        {
            return;
        }
        self.wallpaper_stamps = stamps;
        // Another picture, placing or set of screens: the old pictures don't belong to these
        // screens; the color shows until the new ones are made.
        if wallpaper != self.wallpaper {
            self.pictures.clear();
        }
        self.wallpaper = wallpaper;
        self.picture_sizes = vec![None; self.wallpaper.screens.len()];
        self.read_picture_sizes(cx);
        self.make_pictures(cx);
        cx.notify();
    }

    /// The screens changed (a monitor slept, woke, came or went; a resolution or scale changed).
    /// The window is fitted to the view on a background thread ([`shell_desk::fit_into_view`]):
    /// outside this update, as the move and size Windows tells the window of at once would find
    /// the app busy here and be lost, and off the UI thread, as Explorer keeps it waiting. Now,
    /// and again once the shell has sized its view to the new screens (or work area).
    ///
    /// The shell's layout is taken only once the shell is done with it ([`follow_shell`]).
    fn screens_changed(&mut self, cx: &mut Context<Self>) {
        let key = screens_key();
        let kept = self.layouts_by_screens.get(&key).cloned();
        if let Some(kept) = &kept {
            self.put_places(kept);
        }
        log::info!(
            "desktop: the screens changed ({} now; their icons' places {})",
            key.len(),
            if kept.is_some() { "known" } else { "new" }
        );
        self.screens_key = key;
        self.hold_layout_until = Some(Instant::now() + SCREENS_WAIT_MAX);
        // A read under way is of the screens before.
        self.reading = None;
        // Another change of the screens during the wait makes this one's looks its.
        self.screens_changes = self.screens_changes.wrapping_add(1);
        let change = self.screens_changes;
        let (me, view) = (self.me, self.view);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            for pause in std::iter::once(Duration::ZERO).chain(SCREENS_SETTLE) {
                if !pause.is_zero() {
                    cx.background_executor().timer(pause).await;
                }
                // Off the UI thread: Explorer, busy after the change, makes it wait
                // (`fit_into_view`).
                if let Some(me) = me {
                    cx.background_executor()
                        .spawn(async move { shell_desk::fit_into_view(me, view) })
                        .await;
                }
                let fitted = this.update(cx, |this, _| {
                    this.origin = shell_desk::client_origin(this.view).unwrap_or(this.origin);
                });
                if fitted.is_err() {
                    return;
                }
            }
            // Screens seen before: the icons go back where they were in the shell's view too,
            // not only on Prostor's desktop (Windows 11 left them laid out on the screens there
            // were meanwhile, and its own desktop showed them so once Prostor's wasn't drawn).
            if let Some(kept) = &kept {
                let places: Vec<(String, (i32, i32))> = kept
                    .items
                    .iter()
                    .map(|item| (item.parsing.clone(), item.at))
                    .collect();
                crate::platform::spawn_thread("desk-icons-back", move || {
                    put_items_back(&places, ITEMS_WATCH);
                });
            }
            follow_shell(&this, change, kept, started, cx).await;
        })
        .detach();
    }

    /// The icons where `kept` has them (those it has), until the shell's layout is read again.
    fn put_places(&mut self, kept: &DeskLayout) {
        let at: HashMap<&str, (i32, i32)> = kept
            .items
            .iter()
            .map(|i| (i.parsing.as_str(), i.at))
            .collect();
        for item in &mut self.layout.items {
            if let Some(place) = at.get(item.parsing.as_str()) {
                item.at = *place;
            }
        }
        self.layout.spacing = kept.spacing;
    }

    /// Reads the shell's layout again (at the start, F5, whenever the desktop changed), off the
    /// UI thread: items, places, spacing, View and Sort by, and the files' modified times. An icon
    /// is kept when its file didn't change; the shell's own items (the Recycle Bin, full or empty)
    /// are read again, which costs no disk. The selection forgets what is gone.
    fn reload(&mut self, cx: &mut Context<Self>) {
        // The screens just changed: read once the shell is done (`screens_changed`).
        if self
            .hold_layout_until
            .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        let held = self.held_back.clone();
        let read = cx.background_executor().spawn(async move {
            let layout = shell_desk::layout()?;
            let view = shell_desk::view_state();
            let folders = shell_desk::desktop_folders();
            let stamps = cache::stamps(&folders);
            let holds = unlisted(layout.items.iter().map(|i| i.parsing.as_str()), &folders);
            let lags = !holds.missing.is_empty();
            // Items the shell doesn't list yet: shown at once (in a slow PC it learns of a new file
            // seconds later).
            let fresh = fresh_items(&holds.missing, held.as_ref());
            let held = still_held(&holds.missing, held);
            let own = (
                own_types(&layout),
                folder_links(&layout),
                own_folders(&layout),
            );
            let came = Came {
                fresh,
                gone: holds.gone,
            };
            Some((layout, view, stamps, own, lags, (came, held)))
        });
        // A newer read replaces one still under way (a copy of many files is one read).
        self.reading = Some(cx.spawn(async move |this, cx| {
            let Some((layout, view, stamps, own, lags, (came, held))) = read.await else {
                // The shell not ready yet (a slow logon): read again in a moment, for a while,
                // rather than waiting for a change that may not come.
                let again = this
                    .update(cx, |this, _| {
                        this.failed_reads += 1;
                        this.failed_reads <= READ_TRIES
                    })
                    .unwrap_or(false);
                if again {
                    cx.background_executor().timer(READ_AGAIN).await;
                    let _ = this.update(cx, Self::reload);
                }
                return;
            };
            let again = this
                .update(cx, |this, cx| {
                    this.failed_reads = 0;
                    (this.own_types, this.folder_links, this.own_folders) = own;
                    this.held_back = Some(held);
                    this.take_layout(layout, view, stamps, came, cx);
                    this.lag_reads = if lags { this.lag_reads + 1 } else { 0 };
                    LAG_READS.get(this.lag_reads.wrapping_sub(1)).copied()
                })
                .ok()
                .flatten();
            // The shell still adding a new item: its layout once more in a moment.
            if let Some(pause) = again {
                cx.background_executor().timer(pause).await;
                let _ = this.update(cx, Self::reload);
            }
        }));
    }

    /// The desktop folders read against what the desktop shows, with no word from the shell (a
    /// busy Explorer answers a read of its layout seconds later): items that came show and items
    /// gone go at once; [`Self::reload`] follows with the shell's layout.
    fn look_at_folders(&mut self, cx: &mut Context<Self>) {
        let shown: Vec<String> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.clone())
            .collect();
        let held = self.held_back.clone();
        let look = cx.background_executor().spawn(async move {
            let folders = shell_desk::desktop_folders();
            let holds = unlisted(shown.iter().map(String::as_str), &folders);
            let fresh = fresh_items(&holds.missing, held.as_ref());
            let stamps = cache::stamps(&folders);
            (fresh, holds.gone, stamps)
        });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let (fresh, gone, stamps) = look.await;
            let _ = this.update(cx, |this, cx| {
                if fresh.is_empty() && gone.is_empty() {
                    return;
                }
                let freed = this.drop_gone(&gone);
                this.show_fresh(fresh, freed);
                let names: HashSet<&str> = this
                    .layout
                    .items
                    .iter()
                    .map(|i| i.parsing.as_str())
                    .collect();
                this.pick.keep_only(&names);
                this.read_icons(stamps, &HashSet::new(), cx);
                cx.notify();
            });
        }));
    }

    /// A layout just read: what [`Self::reload`] describes.
    fn take_layout(
        &mut self,
        layout: DeskLayout,
        view: Option<shell_desk::ViewState>,
        stamps: HashMap<String, u64>,
        came: Came,
        cx: &mut Context<Self>,
    ) {
        self.view_state = view;
        self.shown.bin_full = shell_desk::recycle_bin_looks_full();
        // Icons of another size (View › Large icons...) are read again.
        let icon_px = icon_px_of(&layout, self.scale);
        if icon_px != self.icon_px {
            self.icon_px = icon_px;
            self.icons.clear();
            self.kept_icons.clear();
        }
        // Files let go on the empty desktop: the items there before they came, to tell theirs.
        if let Some(new) = shell_desk::take_landing() {
            let before = self
                .layout
                .items
                .iter()
                .map(|i| i.parsing.to_lowercase())
                .collect();
            self.landing = Some((new, before));
        }
        self.layout = layout;
        // Read with the screens settled: where these screens have their icons.
        if self
            .hold_layout_until
            .is_none_or(|until| Instant::now() >= until)
        {
            if self.layouts_by_screens.len() >= SCREENS_KEPT
                && !self.layouts_by_screens.contains_key(&self.screens_key)
            {
                self.layouts_by_screens.clear();
            }
            self.layouts_by_screens
                .insert(self.screens_key.clone(), self.layout.clone());
        }
        // What the shell doesn't show yet (not kept for the screens): items gone go at once, items
        // made here or just come show (a renamed item where it was).
        let freed = self.drop_gone(&came.gone);
        self.keep_coming();
        self.show_fresh(came.fresh, freed);
        let names: HashSet<&str> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.as_str())
            .collect();
        self.pick.keep_only(&names);
        // The item being renamed went (deleted or moved elsewhere): its box goes with it, and the
        // keys come back to the desktop.
        if self
            .renaming
            .as_ref()
            .is_some_and(|r| !names.contains(r.parsing.as_str()))
        {
            self.renaming = None;
            self.refocus = true;
        }
        let stale: Vec<String> = self
            .kept_icons
            .iter()
            .filter(|(name, icon)| {
                !names.contains(name.as_str())
                    || name.starts_with("::")
                    || stamps.get(name.as_str()).is_some_and(|s| *s != icon.stamp)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in &stale {
            self.kept_icons.remove(name);
            if name.starts_with("::") && names.contains(name.as_str()) {
                // Kept on screen until the new one comes.
                continue;
            }
            self.icons.remove(name);
        }
        self.icons.retain(|name, _| names.contains(name.as_str()));
        // The shell's own items are read again all the same; they keep their icon until then.
        let again: HashSet<String> = names
            .iter()
            .filter(|n| n.starts_with("::"))
            .map(|n| (*n).to_owned())
            .collect();
        self.read_icons(stamps, &again, cx);
        self.save_soon(cx);
        self.place_landing(cx);
        self.out_from_under_the_bar(cx);
        self.rename_if_new();
        cx.notify();
    }

    /// Prostor's taskbar moved to another edge (Settings), or keeps one other than the bottom from
    /// the start: the layout is read again once its strip is there, so the icons it covers move out
    /// from under it ([`Self::out_from_under_the_bar`]). Windows' word of the work area changing
    /// doesn't always come for a strip that moves.
    fn follow_taskbar_edge(cx: &mut Context<Self>) {
        use crate::settings::{SettingsStore, TaskbarEdge};
        let settings = SettingsStore::global(cx);
        let mut edge = settings.read(cx).settings.taskbar_edge;
        cx.observe(&settings, move |_, store, cx| {
            let now = store.read(cx).settings.taskbar_edge;
            if now != edge {
                edge = now;
                Self::read_again_after(&BAR_MOVE_READS, cx);
            }
        })
        .detach();
        if edge != TaskbarEdge::Bottom {
            Self::read_again_after(&BAR_MOVE_READS, cx);
        }
    }

    /// Reads the layout again after each of `pauses`, one after the other.
    fn read_again_after(pauses: &'static [Duration], cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            for &pause in pauses {
                cx.background_executor().timer(pause).await;
                if this.update(cx, Self::reload).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Items the taskbar's strip covers more than a quarter of a cell, when Prostor's taskbar keeps
    /// the top or a side of the screen: into the nearest free cells beside it, as the shell moves
    /// them when its own taskbar moves there. The bottom is left to the shell and
    /// [`put_items_back`]; items on no screen (a monitor gone for a moment) stay where they are.
    fn out_from_under_the_bar(&mut self, cx: &mut Context<Self>) {
        use crate::settings::TaskbarEdge;
        let edge = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .taskbar_edge;
        if edge == TaskbarEdge::Bottom {
            return;
        }
        if self
            .hold_layout_until
            .is_some_and(|until| Instant::now() < until)
        {
            log::info!("desktop: the {edge:?} taskbar's icons wait for the layout to settle");
            return;
        }
        let Some((ox, oy)) = shell_desk::client_origin(self.view) else {
            return;
        };
        let (cell_w, cell_h) = self.layout.spacing;
        let (cell_w, cell_h) = (cell_w.max(1), cell_h.max(1));
        let screens = shell_desk::screens();
        let covered = |at: (i32, i32)| {
            let (x, y) = (at.0 + ox, at.1 + oy);
            let Some(screen) = screens.iter().find(|s| {
                let (l, t, r, b) = s.whole;
                (l..r).contains(&x) && (t..b).contains(&y)
            }) else {
                return false;
            };
            let (l, t, r, _) = screen.work;
            match edge {
                TaskbarEdge::Left => l - x > cell_w / 4,
                TaskbarEdge::Top => t - y > cell_h / 4,
                TaskbarEdge::Right => x + cell_w - r > cell_w / 4,
                TaskbarEdge::Bottom => false,
            }
        };
        let under: Vec<(String, (i32, i32))> = self
            .layout
            .items
            .iter()
            .filter(|i| covered(i.at))
            .map(|i| (i.parsing.clone(), i.at))
            .collect();
        log::info!(
            "desktop: {} of {} icons under the {edge:?} taskbar (origin {ox},{oy}, cell \
             {cell_w}x{cell_h}, work areas {:?})",
            under.len(),
            self.layout.items.len(),
            screens.iter().map(|s| s.work).collect::<Vec<_>>()
        );
        if under.is_empty() {
            return;
        }
        let mut others: Vec<(i32, i32)> = self
            .layout
            .items
            .iter()
            .filter(|i| !under.iter().any(|(n, _)| *n == i.parsing))
            .map(|i| i.at)
            .collect();
        let mut places = Vec::with_capacity(under.len());
        for (name, at) in under {
            let area = self.icon_area(at);
            let wanted = (
                at.0.clamp(area.left, area.right),
                at.1.clamp(area.top, area.bottom),
            );
            let place = grid_places(&[wanted], &others, self.layout.spacing, area)[0];
            others.push(place);
            places.push((name, place));
        }
        log::info!(
            "desktop: {} icons moved out from under the taskbar ({edge:?})",
            places.len()
        );
        cx.background_executor()
            .spawn(async move { shell_desk::place_items(&places) })
            .detach();
    }

    /// Where items' top left corners may be (the view's physical pixels) for their whole cells to
    /// stand in the work area of the screen `near` is on (the screen less the taskbars), as on
    /// the shell's desktop: none under a taskbar or past the screen's edge, where Windows would
    /// move them on its own later (the work area changing, Explorer starting again).
    fn icon_area(&self, near: (i32, i32)) -> Area {
        let (cell_w, cell_h) = self.layout.spacing;
        let (cell_w, cell_h) = (cell_w.max(1), cell_h.max(1));
        let whole = shell_desk::client_size(self.view).unwrap_or((i32::MAX, i32::MAX));
        let fallback = Area {
            left: 0,
            top: 0,
            right: whole.0.saturating_sub(cell_w).max(0),
            bottom: whole.1.saturating_sub(cell_h).max(0),
        };
        let Some((ox, oy)) = shell_desk::client_origin(self.view) else {
            return fallback;
        };
        let on_screen = (near.0.saturating_add(ox), near.1.saturating_add(oy));
        let screens = shell_desk::screens();
        let screen = screens
            .iter()
            .find(|s| {
                let (l, t, r, b) = s.whole;
                (l..r).contains(&on_screen.0) && (t..b).contains(&on_screen.1)
            })
            .or_else(|| screens.iter().find(|s| s.primary))
            .or_else(|| screens.first());
        let Some(screen) = screen else {
            return fallback;
        };
        let (l, t, r, b) = screen.work;
        let (left, top) = (l - ox, t - oy);
        Area {
            left,
            top,
            right: (r - ox - cell_w).max(left),
            bottom: (b - oy - cell_h).max(top),
        }
    }

    /// The move (`dx`, `dy`) of items whose top left corners are `ats`, made no longer than keeps
    /// the whole group in the work area: near an edge it stops there as one, its items apart as
    /// they were (each kept inside on its own, they would pile up along the edge).
    fn keep_group_inside(&self, ats: &[(i32, i32)], (dx, dy): (i32, i32)) -> (i32, i32) {
        let (Some(left), Some(top), Some(right), Some(bottom)) = (
            ats.iter().map(|a| a.0).min(),
            ats.iter().map(|a| a.1).min(),
            ats.iter().map(|a| a.0).max(),
            ats.iter().map(|a| a.1).max(),
        ) else {
            return (dx, dy);
        };
        let area = self.icon_area((left.saturating_add(dx), top.saturating_add(dy)));
        let shift = |low: i32, high: i32, by: i32, min: i32, max: i32| {
            // Keep the far edge in, then the near one (a group wider than the desktop keeps its
            // start in view).
            let by = by.min(max.saturating_sub(high));
            by.max(min.saturating_sub(low))
        };
        (
            shift(left, right, dx, area.left, area.right),
            shift(top, bottom, dy, area.top, area.bottom),
        )
    }

    /// `places` (items and their new top left corners) on the shell's grid when its "Align icons
    /// to grid" is on (and "Auto arrange" off, which places them itself): each in the cell
    /// nearest to where it was let go, or the nearest free one when another item has that,
    /// inside the work area, as on the shell's desktop. Windows doesn't snap places set by a
    /// program, so this does.
    fn on_grid(&self, places: Vec<(String, (i32, i32))>) -> Vec<(String, (i32, i32))> {
        let snaps = self
            .view_state
            .is_some_and(|v| v.align_to_grid && !v.auto_arrange);
        let Some((_, first)) = places.first().filter(|_| snaps) else {
            return places;
        };
        let area = self.icon_area(*first);
        let others: Vec<(i32, i32)> = self
            .layout
            .items
            .iter()
            .filter(|i| !places.iter().any(|(n, _)| *n == i.parsing))
            .map(|i| i.at)
            .collect();
        let wanted: Vec<(i32, i32)> = places.iter().map(|(_, at)| *at).collect();
        let snapped = grid_places(&wanted, &others, self.layout.spacing, area);
        places
            .into_iter()
            .zip(snapped)
            .map(|((name, _), at)| (name, at))
            .collect()
    }

    /// Files from another program let go on the empty desktop: as their items come, they move
    /// where the pointer let them go, one under another and then in the next column, as the
    /// shell would have put them in its next free places otherwise.
    fn place_landing(&mut self, cx: &mut Context<Self>) {
        let Some((landing, before)) = self.landing.as_mut() else {
            return;
        };
        if landing.when.elapsed() >= shell_desk::LANDING_WAIT {
            self.landing = None;
            return;
        }
        let file_name = |parsing: &str| {
            Path::new(parsing)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
        };
        let mut come: Vec<String> = Vec::new();
        landing.names.retain(|name| {
            let name = name.to_lowercase();
            let item = self.layout.items.iter().find(|i| {
                !i.parsing.starts_with("::")
                    && !before.contains(&i.parsing.to_lowercase())
                    // Shown before the shell lists it: placed once it does.
                    && !self.coming.iter().any(|c| c.item.parsing == i.parsing)
                    && file_name(&i.parsing).as_deref() == Some(name.as_str())
            });
            match item {
                Some(item) => {
                    come.push(item.parsing.clone());
                    false
                }
                None => true,
            }
        });
        let (at, placed_before) = (landing.at, landing.placed);
        let all = placed_before + come.len() + landing.names.len();
        landing.placed += come.len();
        if landing.names.is_empty() {
            self.landing = None;
        }
        if come.is_empty() {
            return;
        }
        let (cell_w, cell_h) = self.layout.spacing;
        let (cell_w, cell_h) = (cell_w.max(1), cell_h.max(1));
        let icon = i32::try_from(self.icon_px).unwrap_or(48).max(1);
        let per_column = 8;
        // The pointer over the middle of the first icon (an item's place is its icon's corner),
        // the whole block of them on the desktop.
        let columns = i32::try_from(all.div_ceil(8)).unwrap_or(1).max(1);
        let rows = i32::try_from(all.min(8)).unwrap_or(1).max(1);
        let area = self.icon_area(at);
        let first = (
            (at.0 - icon / 2)
                .min(area.right.saturating_sub((columns - 1) * cell_w))
                .max(area.left),
            (at.1 - icon / 2)
                .min(area.bottom.saturating_sub((rows - 1) * cell_h))
                .max(area.top),
        );
        let places: Vec<(String, (i32, i32))> = come
            .into_iter()
            .enumerate()
            .map(|(k, parsing)| {
                let k = i32::try_from(placed_before + k).unwrap_or(0);
                let at = (
                    first.0 + (k / per_column) * cell_w,
                    first.1 + (k % per_column) * cell_h,
                );
                (parsing, at)
            })
            .collect();
        let places = self.on_grid(places);
        for item in &mut self.layout.items {
            if let Some((_, at)) = places.iter().find(|(n, _)| *n == item.parsing) {
                item.at = *at;
            }
        }
        note_moved_by_hand();
        let stored = cx
            .background_executor()
            .spawn(async move { shell_desk::place_items(&places) });
        cx.spawn(async move |this, cx| {
            stored.await;
            let _ = this.update(cx, Self::reload);
        })
        .detach();
    }

    /// Shift+F10 or the menu key: the menu of the selection at the item the keyboard is on, or of
    /// the empty desktop when nothing is selected (`extended`: Shift held, the extra commands).
    fn menu_from_keys(&mut self, extended: bool, window: &mut Window, cx: &mut Context<Self>) {
        let geometry = Geometry::new(&self.layout, window.scale_factor());
        let order: Vec<&str> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.as_str())
            .collect();
        let chosen: Vec<String> = self
            .pick
            .in_order(&order)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let at = self
            .pick
            .cursor()
            .and_then(|c| self.layout.items.iter().find(|i| i.parsing == c))
            .filter(|_| !chosen.is_empty())
            .map(|i| geometry.bounds(i).center());
        if let Some(at) = at {
            self.open_menu(menu::Target::Items(chosen), at, extended, window, cx);
        } else {
            let at = gpui::point(px(32.), px(32.));
            self.open_menu(menu::Target::Empty, at, extended, window, cx);
        }
    }

    /// Alt+Enter: Windows' Properties of the selection.
    fn properties_of_selection(&self, cx: &mut Context<Self>) {
        let order: Vec<&str> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.as_str())
            .collect();
        let paths: Vec<PathBuf> = self
            .pick
            .in_order(&order)
            .into_iter()
            .map(PathBuf::from)
            .collect();
        if paths.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        cx.background_executor()
            .spawn(async move {
                let _ = shell.show_properties(&paths, owner);
            })
            .detach();
    }

    /// Gives this window the keyboard (a click on it), the system's and GPUI's, and watches for
    /// it going to another window: a child window isn't told (no activation of its own), and the
    /// selection then shows as the shell's does for a desktop in the background.
    fn take_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some(me) = self.me else {
            return;
        };
        shell_desk::take_keyboard(me);
        if self.keyboard_watch.is_some() {
            return;
        }
        self.keyboard_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(KEYBOARD_CHECK).await;
                if !shell_desk::has_keyboard(me) {
                    let _ = this.update(cx, |this, cx| {
                        this.keyboard_watch = None;
                        cx.notify();
                    });
                    return;
                }
            }
        }));
    }

    /// The items, each at its place. The one whose whole name shows (selected, with the
    /// keyboard) or that is being renamed is drawn last: its name runs over the items below it,
    /// as on Windows' desktop, not under their icons.
    fn item_views(
        &self,
        geometry: Geometry,
        focused: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cursor = self.pick.cursor().map(str::to_owned);
        let whole = self.layout.items.iter().position(|item| {
            self.rename_box(&item.parsing).is_some()
                || (focused
                    && cursor.as_deref() == Some(item.parsing.as_str())
                    && self.pick.is_selected(&item.parsing))
        });
        let mut items: Vec<AnyElement> = self
            .layout
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let selected = self.pick.is_selected(&item.parsing);
                let on_cursor = cursor.as_deref() == Some(item.parsing.as_str());
                let look = Look {
                    chosen: match (selected, focused) {
                        (false, _) => Chosen::No,
                        (true, true) => Chosen::Focused,
                        (true, false) => Chosen::Unfocused,
                    },
                    ring: on_cursor && focused && self.keys_used,
                    whole_name: selected && on_cursor && focused,
                    fading: self.hover_fade(&item.parsing),
                    bin_full: self.shown.bin_full,
                    own_kind: if self.folder_links.contains(&item.parsing) {
                        Some((arke_core::filetype::FileKind::Folder, true))
                    } else if self.own_folders.contains(&item.parsing) {
                        Some((arke_core::filetype::FileKind::Folder, false))
                    } else {
                        own_kind(item, &self.own_types).map(|kind| (kind, false))
                    },
                    rename: self.rename_box(&item.parsing).map(|input| {
                        let typed = input.read(cx).text().to_owned();
                        let width = rename::text_width(window, &typed);
                        (input, width)
                    }),
                    drag: Some(self.drag_of(&item.parsing)),
                };
                let image = self.icons.get(&item.parsing).cloned();
                Self::item_view(ix, item, image, geometry, look, cx)
            })
            .collect();
        if let Some(ix) = whole {
            let on_top = items.remove(ix);
            items.push(on_top);
        }
        items
    }

    /// What waits for a frame, which has the window: the keys back to the desktop (the box that
    /// had them went), a new item's rename (it came).
    fn before_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.refocus) {
            window.focus(&self.focus, cx);
        }
        if let Some(name) = self.rename_soon.take() {
            self.start_rename(&name, window, cx);
            self.type_held_keys(window, cx);
        }
    }

    /// Whether the desktop has the keyboard: GPUI's focus here and the system's on this window.
    fn has_keyboard(&self, window: &Window) -> bool {
        self.focus.is_focused(window) && self.me.is_some_and(shell_desk::has_keyboard)
    }

    /// Tells the drop target where the items that take files are (folders, the Recycle Bin,
    /// programs), in the window's client pixels, when that changed.
    fn note_drop_spots(&mut self, geometry: &Geometry, scale: f32) {
        let Some(me) = self.me else {
            return;
        };
        let at = |v: Pixels| (f32::from(v) * scale).round() as i32;
        let spots: Vec<((i32, i32, i32, i32), String)> = self
            .layout
            .items
            .iter()
            .filter(|item| item.kind != shell_desk::ItemKind::Other)
            .map(|item| {
                // The icon only, as for Prostor's own drags (`Geometry::icon_rect`).
                let b = geometry.icon_rect(item);
                let (left, top) = (at(b.origin.x), at(b.origin.y));
                (
                    (left, top, left + at(b.size.width), top + at(b.size.height)),
                    item.parsing.clone(),
                )
            })
            .collect();
        if spots != self.drop_spots {
            shell_desk::set_drop_spots(me, spots.clone());
            self.drop_spots = spots;
        }
    }

    /// Opens the selected items, off the UI thread (a program's start can take a while): what
    /// Prostor shows (folders, shortcuts to them, This PC, the Recycle Bin) in Prostor, the rest
    /// as the shell's desktop opens it.
    fn open_selected(&self, cx: &mut Context<Self>) {
        let order = self.order();
        let chosen: Vec<(String, shell_desk::ItemKind)> = self
            .pick
            .in_order(&order)
            .into_iter()
            .filter_map(|parsing| {
                let item = self.layout.items.iter().find(|i| i.parsing == parsing)?;
                Some((item.parsing.clone(), item.kind))
            })
            .collect();
        if chosen.is_empty() {
            return;
        }
        // The desktop's pictures in its order, for the photo viewer to step through.
        let pictures: Vec<PathBuf> = order
            .iter()
            .map(PathBuf::from)
            .filter(|p| crate::photos::opens(p) && !p.starts_with("::"))
            .collect();
        // The window that opens comes forward: this process had the click.
        shell_desk::let_others_forward();
        cx.background_executor()
            .spawn(async move {
                for (parsing, kind) in chosen {
                    let path = PathBuf::from(&parsing);
                    if crate::photos::opens(&path) && open_photo_in_prostor(&path, &pictures) {
                        continue;
                    }
                    let shown = prostor_target(&parsing, kind).is_some_and(open_in_prostor);
                    if !shown && !shell_desk::open(&parsing) {
                        log::warn!("desktop: couldn't open an item");
                    }
                }
            })
            .detach();
    }

    /// Left press on the empty desktop: the selection goes (unless Ctrl is held) and a marquee
    /// starts.
    fn press_empty(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(cx);
        self.rename_wait = None;
        self.commit_rename(window, cx);
        self.take_keyboard(window, cx);
        self.keys_used = false;
        let toggle = event.modifiers.control;
        if !toggle {
            self.pick.clear();
        }
        self.marquee = Some(Marquee {
            from: event.position,
            to: event.position,
            base: self.pick.snapshot(),
            toggle,
        });
        cx.notify();
    }

    /// The pointer moved: a marquee being drawn follows it, selecting what it covers.
    fn pointer_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(marquee) = self.marquee.as_mut() else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.marquee = None;
            cx.notify();
            return;
        }
        marquee.to = event.position;
        let area = marquee.area();
        let geometry = Geometry::new(&self.layout, window.scale_factor());
        let inside: Vec<&str> = self
            .layout
            .items
            .iter()
            .filter(|i| geometry.bounds(i).intersects(&area))
            .map(|i| i.parsing.as_str())
            .collect();
        self.pick
            .set_marquee(&marquee.base, &inside, marquee.toggle);
        cx.notify();
    }

    /// The left button came up: a marquee ends; a pending release selection is dropped.
    fn left_released(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.release_selects = None;
        if self.marquee.take().is_some() {
            cx.notify();
        }
    }

    /// The keys that aren't moves: the rename box's and the menu's own first, then F2, Shift+F10
    /// and the menu key, Alt+Enter. Whether the key was one of them.
    fn command_key(
        &mut self,
        key: &str,
        m: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The rename box takes its own keys.
        if self.renaming.is_some() {
            return true;
        }
        if self.menu.is_some() && self.menu_key(key, window, cx) {
            return true;
        }
        if key == "f2" && !m.control && !m.alt {
            if let Some(name) = self.pick.cursor().map(str::to_owned)
                && self.pick.is_selected(&name)
            {
                self.start_rename(&name, window, cx);
            }
            return true;
        }
        if (key == "f10" && m.shift) || key == "menu" || key == "contextmenu" || key == "apps" {
            self.menu_from_keys(m.shift, window, cx);
            return true;
        }
        if key == "enter" && m.alt {
            self.properties_of_selection(cx);
            return true;
        }
        if key == "delete" && !m.control && !m.alt {
            self.delete_selected(m.shift, cx);
            return true;
        }
        if m.control && !m.alt && !m.shift {
            match key {
                "c" | "insert" => self.clip_selected(false),
                "x" => self.clip_selected(true),
                "v" => self.paste_here(cx),
                "z" => self.undo_last(cx),
                "y" => self.redo_last(cx),
                _ => return false,
            }
            return true;
        }
        if m.control && m.shift && !m.alt {
            match key {
                "n" => self.create_new(create::NewThing::Folder, None, cx),
                "z" => self.redo_last(cx),
                _ => return false,
            }
            return true;
        }
        if m.shift && !m.control && !m.alt && key == "insert" {
            self.paste_here(cx);
            return true;
        }
        false
    }

    /// The selected items that are files or folders (not This PC, the Recycle Bin...).
    fn selected_paths(&self) -> Vec<PathBuf> {
        let order = self.order();
        self.pick
            .in_order(&order)
            .into_iter()
            .filter(|parsing| !parsing.starts_with("::"))
            .map(PathBuf::from)
            .collect()
    }

    /// Delete and Shift+Delete on the desktop: to the Recycle Bin, or for good, with Windows' own
    /// confirmation and progress, as on the shell's desktop.
    fn delete_selected(&mut self, permanent: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let owner = self.me;
        if permanent {
            // Windows asks first, as on its desktop; nothing to undo.
            let done = cx
                .background_executor()
                .spawn(async move { shell_desk::delete_items(&paths, true, owner) });
            cx.spawn(async move |this, cx| {
                done.await;
                let _ = this.update(cx, Self::reload);
            })
            .detach();
            return;
        }
        // To the Recycle Bin through the shell's engine, which asks as Windows' Recycle Bin is
        // set to and tells where each item went, so Ctrl+Z puts them back.
        let shell = Arc::clone(&self.shell);
        let done = cx.background_executor().spawn(async move {
            let op = crate::shell::FileOp::Delete {
                paths,
                recycle: true,
            };
            let (_, undo) = shell.file_op_undoable(&op, owner);
            (op, undo)
        });
        cx.spawn(async move |this, cx| {
            let (op, undo) = done.await;
            let _ = this.update(cx, |this, cx| {
                this.note_done(op, undo);
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Ctrl+C and Ctrl+X on the desktop: the selected files on the clipboard, as the file list
    /// puts them (`explorer/ops.rs`).
    fn clip_selected(&self, cut: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.shell);
        crate::platform::spawn_thread("desk-clipboard", move || {
            let files = crate::shell::ClipboardFiles { paths, cut };
            if let Err(err) = shell.set_clipboard_files(&files) {
                log::warn!("desktop: the clipboard didn't take the files: {err:?}");
            }
        });
    }

    /// Ctrl+V on the desktop: the files on the clipboard copied (moved, when they were cut) into
    /// the desktop folder.
    fn paste_here(&mut self, cx: &mut Context<Self>) {
        let Some(dest) = shell_desk::desktop_folder() else {
            return;
        };
        let shell = Arc::clone(&self.shell);
        let owner = self.me;
        let done = cx.background_executor().spawn(async move {
            let Ok(Some((files, seq))) = shell.clipboard_files() else {
                return None;
            };
            let cut = files.cut;
            let op = if cut {
                crate::shell::FileOp::Move {
                    sources: files.paths,
                    dest,
                }
            } else {
                crate::shell::FileOp::Copy {
                    sources: files.paths,
                    dest,
                }
            };
            let (result, undo) = shell.file_op_undoable(&op, owner);
            // Cut files are pasted once, as in File Explorer: the clipboard lets them go (unless
            // something else was put on it meanwhile).
            if result.is_ok() && cut {
                shell.clear_clipboard_if(seq);
            }
            Some((op, undo))
        });
        cx.spawn(async move |this, cx| {
            if let Some((op, undo)) = done.await {
                let _ = this.update(cx, |this, cx| {
                    this.note_done(op, undo);
                    this.reload(cx);
                });
            }
        })
        .detach();
    }

    /// Keys on the desktop: arrows (Shift extends, Ctrl moves the keyboard only), Home and End,
    /// Enter opens, Ctrl+A, Ctrl+Space, Escape, F5 reads the desktop again, and letters go to the
    /// next item whose name starts so.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.keys_seen = self.keys_seen.wrapping_add(1);
        let keystroke = &event.keystroke;
        if self.hold_key_for_new(keystroke) {
            return;
        }
        let m = keystroke.modifiers;
        let key = keystroke.key.as_str();
        if self.command_key(key, m, window, cx) {
            return;
        }
        let order: Vec<String> = self.order().into_iter().map(str::to_owned).collect();
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        let cursor_ix = self
            .pick
            .cursor()
            .and_then(|c| order.iter().position(|n| *n == c));
        let target = if let Some(way) = Way::of_key(key) {
            let geometry = Geometry::new(&self.layout, window.scale_factor());
            let spots: Vec<_> = self.layout.items.iter().map(|i| geometry.spot(i)).collect();
            Some(match cursor_ix {
                Some(ix) => pick::nearest(&spots, ix, way).unwrap_or(ix),
                None => 0,
            })
        } else {
            match key {
                "home" => Some(0),
                "end" => order.len().checked_sub(1),
                _ => None,
            }
        };
        if let Some(target) = target {
            let Some(name) = order.get(target).copied() else {
                return;
            };
            self.keys_used = true;
            if m.shift {
                self.pick.extend(&order, name, m.control);
            } else if m.control {
                self.pick.move_cursor(name);
            } else {
                self.pick.select_only(name);
            }
            cx.notify();
            return;
        }
        match key {
            "enter" if !m.alt && !m.control => self.open_selected(cx),
            "a" if m.control && !m.alt => {
                self.pick.select_all(&order);
                cx.notify();
            }
            "space" if m.control => {
                if let Some(name) = self.pick.cursor().map(str::to_owned) {
                    self.pick.toggle(&name);
                    self.keys_used = true;
                    cx.notify();
                }
            }
            "escape" => {
                self.pick.clear();
                cx.notify();
            }
            "f5" => self.reload(cx),
            _ if !m.control && !m.alt && !m.platform => {
                let Some(ch) = keystroke
                    .key_char
                    .as_deref()
                    .filter(|c| c.chars().count() == 1 && !c.trim().is_empty())
                else {
                    return;
                };
                let fresh = self.typed.1.is_none_or(|t| t.elapsed() > TYPING_PAUSE);
                if fresh {
                    self.typed.0.clear();
                }
                self.typed.0.push_str(ch);
                self.typed.1 = Some(Instant::now());
                let names: Vec<&str> = self.layout.items.iter().map(|i| i.name.as_str()).collect();
                if let Some(found) = pick::find_by_prefix(&names, cursor_ix, &self.typed.0)
                    && let Some(name) = order.get(found).copied()
                {
                    self.keys_used = true;
                    self.pick.select_only(name);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// What the shell reported, for the fork's screenshots.
    fn diagnostics_view(&self, scale: f32) -> AnyElement {
        let lines = [
            format!(
                "view {:?} origin {:?} scale {scale}",
                self.view, self.origin
            ),
            format!(
                "items {} spacing {:?} icon {} first {:?}",
                self.layout.items.len(),
                self.layout.spacing,
                self.layout.icon_size,
                self.layout
                    .items
                    .iter()
                    .take(3)
                    .map(|i| i.at)
                    .collect::<Vec<_>>()
            ),
            format!(
                "wallpaper {:?} screens {:?} selected {} keys {} keyboard {} keeper {}",
                self.wallpaper.fit,
                self.wallpaper
                    .screens
                    .iter()
                    .map(|s| (s.rect, s.picture.is_some()))
                    .collect::<Vec<_>>(),
                self.pick.len(),
                self.keys_seen,
                self.me.is_some_and(shell_desk::has_keyboard),
                self.keeper.is_some()
            ),
        ];
        div()
            .absolute()
            .right(px(16.))
            .bottom(px(64.))
            .p(px(8.))
            .bg(theme::paper())
            .text_color(theme::text())
            .text_size(theme::fs_12())
            .children(lines.into_iter().map(|line| div().child(line)))
            .into_any_element()
    }
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.before_frame(window, cx);
        self.sync_menu_popups(cx);
        let scale = window.scale_factor().max(0.5);
        self.scale = scale;
        let geometry = Geometry::new(&self.layout, scale);
        self.note_drop_spots(&geometry, scale);
        let focused = self.has_keyboard(window);
        let (r, g, b) = self.wallpaper.background;
        let background = rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
        let wallpaper = wallpaper::Placed {
            wallpaper: &self.wallpaper,
            natural: &self.picture_sizes,
            scaled: &self.pictures,
            origin: self.origin,
            scale,
        }
        .elements();
        let items = self.item_views(geometry, focused, window, cx);
        let marquee = self.marquee.as_ref().map(|m| {
            let area = m.area();
            div()
                .absolute()
                .left(area.origin.x)
                .top(area.origin.y)
                .w(area.size.width)
                .h(area.size.height)
                .border_1()
                .when(self.shown.translucent_marquee, |d| {
                    d.bg(theme::desk_marquee())
                        .border_color(theme::desk_marquee_edge())
                })
                .when(!self.shown.translucent_marquee, |d| {
                    d.border_dashed()
                        .border_color(theme::desk_marquee_outline())
                })
        });
        div()
            .id("desk")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(background)
            .font_family(LABEL_FONT)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press_empty))
            .on_scroll(cx.listener(Self::wheel))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.commit_rename(window, cx);
                    this.take_keyboard(window, cx);
                    this.pick.clear();
                    this.open_menu(
                        menu::Target::Empty,
                        event.position,
                        event.modifiers.shift,
                        window,
                        cx,
                    );
                }),
            )
            .on_mouse_move(cx.listener(Self::pointer_moved))
            .on_drag_move::<dnd::DraggedDesk>(cx.listener(Self::dragging))
            .on_drop(cx.listener(|this, dragged: &dnd::DraggedDesk, window, cx| {
                this.drop_on_empty(dragged, window.mouse_position(), cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::left_released))
            .children(wallpaper)
            .children(items)
            .children(marquee)
            .when(self.shown.diagnostics, |d| {
                d.child(self.diagnostics_view(scale))
            })
    }
}

/// Where items' top left corners may be, in the shell view's physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// Rings of cells searched around the one wanted for a free one.
const FREE_CELL_RINGS: i32 = 64;

/// The grid of cells `spacing` apart over `area`, and the cells the items at `others` take. The
/// grid lies where those items are (their corners modulo the spacing); with none, it starts at the
/// area's corner.
struct Cells {
    origin: (i32, i32),
    step: (i32, i32),
    /// The cells wholly inside the area. They start at its edges (an item stands in its cell as
    /// far in as the grid's items stand from the screen's edge), so an item's corner may come
    /// that much past `area.right` and `area.bottom`, which are for a cell's corner.
    cols: std::ops::RangeInclusive<i32>,
    rows: std::ops::RangeInclusive<i32>,
    taken: HashSet<(i32, i32)>,
}

impl Cells {
    fn new(others: &[(i32, i32)], spacing: (i32, i32), area: Area) -> Self {
        let (sx, sy) = (spacing.0.max(1), spacing.1.max(1));
        let origin = {
            let mut counts: HashMap<(i32, i32), usize> = HashMap::new();
            for &(x, y) in others {
                *counts
                    .entry((x.rem_euclid(sx), y.rem_euclid(sy)))
                    .or_default() += 1;
            }
            counts
                .into_iter()
                .max_by_key(|&(offset, n)| (n, std::cmp::Reverse(offset)))
                .map_or_else(
                    || (area.left.rem_euclid(sx), area.top.rem_euclid(sy)),
                    |(o, _)| o,
                )
        };
        let margin = (
            (origin.0 - area.left).rem_euclid(sx),
            (origin.1 - area.top).rem_euclid(sy),
        );
        let first_col = (area.left + margin.0 - origin.0).div_euclid(sx);
        let first_row = (area.top + margin.1 - origin.1).div_euclid(sy);
        let last_col = (area.right + margin.0 - origin.0)
            .div_euclid(sx)
            .max(first_col);
        let last_row = (area.bottom + margin.1 - origin.1)
            .div_euclid(sy)
            .max(first_row);
        let mut cells = Self {
            origin,
            step: (sx, sy),
            cols: first_col..=last_col,
            rows: first_row..=last_row,
            taken: HashSet::new(),
        };
        cells.taken = others.iter().map(|&at| cells.nearest(at)).collect();
        cells
    }

    /// The cell nearest to the corner `(x, y)` (not kept inside the area).
    fn nearest(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let near = |v: i32, o: i32, s: i32| {
            let from = v - o;
            from.div_euclid(s) + i32::from(from.rem_euclid(s) * 2 >= s)
        };
        (
            near(x, self.origin.0, self.step.0),
            near(y, self.origin.1, self.step.1),
        )
    }

    /// The top left corner of an item in `cell`.
    fn at(&self, (col, row): (i32, i32)) -> (i32, i32) {
        (
            self.origin.0 + col * self.step.0,
            self.origin.1 + row * self.step.1,
        )
    }

    fn inside(&self, (col, row): (i32, i32)) -> bool {
        self.cols.contains(&col) && self.rows.contains(&row)
    }
}

/// The top left corners on the grid of cells `spacing` apart for items let go at `wanted`, the
/// items staying put at `others`: each in the cell nearest to where it was let go, or the nearest
/// free one, inside `area` ([`Cells`]).
fn grid_places(
    wanted: &[(i32, i32)],
    others: &[(i32, i32)],
    spacing: (i32, i32),
    area: Area,
) -> Vec<(i32, i32)> {
    let mut cells = Cells::new(others, spacing, area);
    wanted
        .iter()
        .map(|&at| {
            let near = cells.nearest(at);
            let want = (
                near.0.clamp(*cells.cols.start(), *cells.cols.end()),
                near.1.clamp(*cells.rows.start(), *cells.rows.end()),
            );
            let cell = (0..=FREE_CELL_RINGS)
                .find_map(|ring| {
                    let mut ring_cells: Vec<(i32, i32)> = (-ring..=ring)
                        .flat_map(|dc| (-ring..=ring).map(move |dr| (dc, dr)))
                        .filter(|&(dc, dr)| dc.abs().max(dr.abs()) == ring)
                        .map(|(dc, dr)| (want.0 + dc, want.1 + dr))
                        .filter(|&cell| cells.inside(cell) && !cells.taken.contains(&cell))
                        .collect();
                    // Nearest first; on a tie, down the column first, as the shell fills it.
                    ring_cells.sort_by_key(|&(c, r)| {
                        let (dc, dr) = (c - want.0, r - want.1);
                        (dc * dc + dr * dr, dc.abs(), r, c)
                    });
                    ring_cells.first().copied()
                })
                .unwrap_or(want);
            cells.taken.insert(cell);
            cells.at(cell)
        })
        .collect()
}

/// Where the shell puts a new item on its desktop, the items at `others` staying put: the first
/// free cell down the columns from the top left of `area` (its corner when every cell is taken).
fn first_free_place(others: &[(i32, i32)], spacing: (i32, i32), area: Area) -> (i32, i32) {
    let cells = Cells::new(others, spacing, area);
    let first = (*cells.cols.start(), *cells.rows.start());
    let free = cells
        .cols
        .clone()
        .flat_map(|col| cells.rows.clone().map(move |row| (col, row)))
        .find(|cell| !cells.taken.contains(cell));
    cells.at(free.unwrap_or(first))
}

#[cfg(test)]
mod grid_tests {
    use super::{Area, first_free_place, grid_places};

    #[test]
    fn a_new_item_takes_the_first_free_cell_down_the_columns() {
        // Cells 100 x 120 from (10, 2): the first column full (six rows), the second's top taken.
        let mut others: Vec<(i32, i32)> = (0..6).map(|r| (10, 2 + 120 * r)).collect();
        others.push((110, 2));
        assert_eq!(first_free_place(&others, (100, 120), AREA), (110, 122));
        // Nothing there: the area's corner.
        assert_eq!(first_free_place(&[], (100, 120), AREA), (0, 0));
    }

    const AREA: Area = Area {
        left: 0,
        top: 0,
        right: 900,
        bottom: 600,
    };

    #[test]
    fn an_icon_let_go_between_cells_takes_the_nearest() {
        // Cells 100 x 120 from (10, 2), where the others stand.
        let others = [(10, 2), (10, 122)];
        assert_eq!(
            grid_places(&[(352, 300)], &others, (100, 120), AREA),
            [(310, 242)]
        );
        assert_eq!(
            grid_places(&[(371, 310)], &others, (100, 120), AREA),
            [(410, 362)]
        );
    }

    #[test]
    fn a_cell_taken_sends_it_to_the_nearest_free_one() {
        let others = [(10, 2), (10, 122), (110, 2)];
        // Let go on the second icon of the first column: below it.
        assert_eq!(
            grid_places(&[(12, 125)], &others, (100, 120), AREA),
            [(10, 242)]
        );
        // Two let go on the same cell: the second goes next to the first.
        let two = grid_places(&[(410, 242), (412, 244)], &others, (100, 120), AREA);
        assert_eq!(two[0], (410, 242));
        assert_ne!(two[1], two[0]);
    }

    #[test]
    fn no_icon_stands_past_the_work_area() {
        let others = [(10, 2)];
        // Past the right and bottom (under the taskbar): the last whole cells, which end at the
        // area's edges (1000 x 720).
        assert_eq!(
            grid_places(&[(2000, 2000)], &others, (100, 120), AREA),
            [(910, 602)]
        );
        // Past the left and top: the first cell is taken, so the one below it.
        assert_eq!(
            grid_places(&[(-300, -50)], &others, (100, 120), AREA),
            [(10, 122)]
        );
    }
}
