//! Arke's taskbar (docs/fork/SHELL.md, "Панель задач"): a window of the desktop's process at the
//! bottom of each screen, keeping its strip as an app bar so maximized windows stop at it, while
//! Windows' own taskbar is hidden (and given back whenever this process ends, `desk_host.rs`).
//!
//! It shows what Windows' does, one button per app: the pinned programs in Windows' order, then
//! the other apps' windows; the window in front lit, a window asking for attention marked. A
//! click brings an app's window forward or minimizes the one in front; an app with several
//! windows lists them over its button, as does resting the pointer on it. Windows' own panels
//! (Start, search, quick settings, notifications, the calendar) open through the keys Windows
//! gives them, so everything Windows has stays reachable.

mod groups;
mod overview;
mod state;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, Context, Entity, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, RenderImage, SharedString, Subscription, Task, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, img,
    point, prelude::*, px, size,
};
use rust_i18n::t;

use crate::assets::Icon;
use crate::components::menu_row::MenuRow;
use crate::instance::Request;
use crate::platform::desk::{
    self as shell_desk, ClockFace, DeskChange, Edge, Half, Medium, Panel, Reach, Screen, StartKey,
    Status, Strip, TrayClick, TrayIconId,
};
use crate::platform::types::WindowRef;
use crate::settings::TaskbarEdge;
use crate::theme::{self, UiFont as _};
use groups::GroupKey;
use state::{Input, Tasks};

/// The taskbar's height in pixels at 100 %, as Windows 11's.
const BAR_H: f32 = 48.;

/// A button's size, and its icon's.
const TILE_W: f32 = 44.;
const TILE_H: f32 = 40.;

thread_local! {
    /// The tiles' and tools' height in the bar drawn now: [`TILE_H`] in a bar of Prostor's own
    /// height, less in one as thin as Windows 10's taskbar (40 px), so the running line under a
    /// button stays in the bar. Set where the bar is drawn ([`Bar::render`]).
    static TILE: std::cell::Cell<f32> = const { std::cell::Cell::new(TILE_H) };
}

/// The tiles' height for a bar `bar_h` logical pixels high.
fn tile_height(bar_h: f32) -> f32 {
    (bar_h - 6.).clamp(24., TILE_H)
}

/// The tiles' height in the bar drawn now ([`TILE`]).
fn tile_h() -> gpui::Pixels {
    px(TILE.with(std::cell::Cell::get))
}
const TILE_ICON: f32 = 24.;

/// Up to how many windows an app's list shows their pictures.
const PREVIEWS_UP_TO: usize = 4;

/// A window's picture's room in the list.
const PREVIEW_W: f32 = 236.;
const PREVIEW_H: f32 = 132.;

/// How many notification area icons show on the bar; the rest are listed under "^".
const TRAY_INLINE: usize = 8;

/// A notification area icon's width, and its picture's side.
const TRAY_W: f32 = 30.;
const TRAY_ICON: f32 = 16.;

/// How long after it opens a bar asks for its strip once more.
const SETTLE: Duration = Duration::from_millis(1500);

/// How long the pointer rests on a button before its windows are listed over it.
const HOVER_OPEN: Duration = Duration::from_millis(450);

/// How long after the bars opened the desktop's icons the swap of the taskbars moved are put
/// back: the bars' strips are kept on their first frames.
const ICONS_BACK_AFTER: Duration = Duration::from_millis(2500);

/// How long files dragged over a button rest there before its window comes forward (to drop them
/// into it), as on Windows' taskbar.
const DRAG_RAISE: Duration = Duration::from_millis(600);

/// A button whose program is starting bounces, as macOS's Dock does, until a window of it
/// shows or this long has passed: one hop takes [`HOP`], [`HOP_UP`] pixels high.
const LAUNCH_BOUNCE: Duration = Duration::from_secs(6);
const HOP: Duration = Duration::from_millis(560);
const HOP_UP: f32 = 7.;

/// The least time between the two clicks that quit Prostor: less is a double click.
const QUIT_PAUSE: Duration = Duration::from_millis(400);

/// How long a list opened by resting the pointer stays after the pointer left it and its button.
const HOVER_CLOSE: Duration = Duration::from_millis(300);

/// The next list's number.
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Runs `work`, and logs it when it held the UI thread long (a call Windows makes wait).
fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let done = work();
    let took = started.elapsed();
    if took >= Duration::from_millis(200) {
        log::info!("taskbar: {what} took {} ms", took.as_millis());
    }
    done
}

/// The taskbars: one per screen, and what they all show.
pub(super) struct Taskbars {
    tasks: Entity<Tasks>,
    /// Each screen's bar, by the screen's id.
    bars: Vec<(isize, WindowHandle<Bar>)>,
    /// Windows' taskbar is hidden (its state written down first).
    native_hidden: bool,
    /// The overview of the windows (Win+Tab), while it is open or closing.
    overview: Option<overview::Open>,
    /// Alt+Tab, while Alt is held (`overview::switch`).
    switcher: Option<overview::Switcher>,
}

/// The taskbars, shared with what follows the desktop's changes.
pub(super) type Shared = Rc<RefCell<Taskbars>>;

/// Opens a taskbar on every screen and hides Windows' own.
pub(super) fn start(cx: &mut App) -> Shared {
    let tasks = cx.new(Tasks::new);
    let shared = Rc::new(RefCell::new(Taskbars {
        tasks,
        bars: Vec::new(),
        native_hidden: false,
        overview: None,
        switcher: None,
    }));
    // Where the desktop's icons are before Windows' taskbar gives its strip up and Prostor's
    // takes one: the change of the work area between can move icons, all of them on some PCs, and
    // Windows doesn't move them back. They are put back once the bars have their strips. Where
    // Windows laid them all out again already (Windows' taskbar given back a moment ago at the
    // start), where Prostor's desktop last saw them.
    let before = crate::desk::items_as_last_seen();
    arrange(&shared, false, cx);
    // Only where Prostor's bar takes the strip Windows' gave up (the bottom): at another edge the
    // places before are under the bar now, and Windows moves those icons out of its way.
    let same_edge = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .taskbar_edge
        == TaskbarEdge::Bottom;
    if let Some(before) = before.filter(|_| same_edge) {
        crate::platform::spawn_thread("desk-icons-back", move || {
            std::thread::sleep(ICONS_BACK_AFTER);
            crate::desk::put_items_back(&before, crate::desk::ITEMS_WATCH);
        });
    }
    // The time zones of Windows' additional clocks, read ahead off this thread.
    crate::platform::spawn_thread("time-zones", shell_desk::read_time_zones);
    // After Windows' taskbar is hidden: from now on its app bar questions come to this process.
    let icons = shell_desk::host_tray();
    let tasks = shared.borrow().tasks.clone();
    tasks.update(cx, |tasks, cx| tasks.follow_tray(icons, cx));
    // The Windows key alone opens the launcher, as Start's button does; Win+Tab the overview of
    // the windows, instead of Windows' Task View; Alt+Tab Prostor's switcher, which shows the
    // overview too when Alt is held a moment.
    let presses = shell_desk::watch_start_key();
    let for_keys = Rc::downgrade(&shared);
    cx.spawn(async move |cx| {
        while let Ok(key) = presses.recv_async().await {
            if !matches!(key, StartKey::Launcher | StartKey::InputKeys) {
                log::info!("taskbar: {key:?}");
            }
            cx.update(|cx| match key {
                StartKey::Launcher => ask_for_launcher(false, cx),
                StartKey::Overview => {
                    if let Some(shared) = for_keys.upgrade() {
                        overview::toggle(&shared, cx);
                    }
                }
                StartKey::Switch { back, first } => {
                    if let Some(shared) = for_keys.upgrade() {
                        if first {
                            overview::switch_cancel(&shared, cx);
                        }
                        overview::switch(&shared, back, cx);
                    }
                }
                StartKey::SwitchEnd => {
                    if let Some(shared) = for_keys.upgrade() {
                        overview::switch_end(&shared, cx);
                    }
                }
                StartKey::SwitchCancel => {
                    if let Some(shared) = for_keys.upgrade() {
                        overview::switch_cancel(&shared, cx);
                    }
                }
                StartKey::InputKeys => {
                    if let Some(shared) = for_keys.upgrade() {
                        let tasks = shared.borrow().tasks.clone();
                        tasks.update(cx, Tasks::input_soon);
                    }
                }
                StartKey::Number {
                    n,
                    shift,
                    ctrl,
                    alt,
                } => {
                    if let Some(shared) = for_keys.upgrade() {
                        number_key(&shared, n, Keys { shift, ctrl, alt }, cx);
                    }
                }
            });
        }
    })
    .detach();
    shared
}

/// The keys held with a Windows key and a digit ([`number_key`]).
#[derive(Clone, Copy)]
struct Keys {
    shift: bool,
    ctrl: bool,
    alt: bool,
}

/// Win+1 ... Win+9, Win+0 (the tenth): the button in that place on the bar, from the left, as
/// Windows does with its taskbar's (Artur: they did nothing). Its app starts when it has no
/// window, or with Shift a new one; its window comes forward, or goes down when it is in front
/// already and alone; with several, each press brings the next one, from the one used last; Ctrl
/// brings the one used last; Alt opens the button's menu.
fn number_key(shared: &Shared, n: u8, keys: Keys, cx: &mut App) {
    let (tasks, bar) = {
        let shared = shared.borrow();
        let bar = shared
            .bars
            .iter()
            .find(|(_, bar)| bar.read(cx).is_ok_and(|b| b.screen.primary))
            .or_else(|| shared.bars.first())
            .map(|(_, bar)| *bar);
        (shared.tasks.clone(), bar)
    };
    let Some(bar) = bar else {
        return;
    };
    let found = {
        let tasks = tasks.read(cx);
        tasks
            .groups
            .get(usize::from(n).saturating_sub(1))
            .map(|group| {
                let mut windows: Vec<WindowRef> =
                    tasks.windows_of(group).map(|w| w.window).collect();
                // The one used last first.
                windows.sort_by_key(|w| {
                    tasks
                        .recent
                        .iter()
                        .position(|r| r == w)
                        .unwrap_or(usize::MAX)
                });
                (group.key.clone(), windows, tasks.active)
            })
    };
    let Some((key, windows, active)) = found else {
        return;
    };
    let _ = bar.update(cx, |bar, window, cx| {
        if keys.alt {
            bar.open_group_menu_by_keys(&key, window, cx);
            return;
        }
        if keys.shift || windows.is_empty() {
            bar.launch(&key, cx);
            return;
        }
        bar.close_list(cx);
        let next = match active.and_then(|a| windows.iter().position(|&w| w == a)) {
            Some(_) if keys.ctrl => windows[0],
            Some(at) if windows.len() > 1 => windows[(at + 1) % windows.len()],
            Some(at) => {
                if !shell_desk::is_minimized(windows[at]) {
                    shell_desk::minimize(windows[at]);
                    return;
                }
                windows[at]
            }
            None => windows[0],
        };
        shell_desk::bring_forward(next);
    });
}

/// A button being dragged to another place on the bar: its key, and its picture under the
/// pointer.
#[derive(Clone)]
struct ButtonDrag {
    key: GroupKey,
    picture: Option<Arc<RenderImage>>,
}

impl Render for ButtonDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size(px(TILE_W))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .bg(theme::card())
            .opacity(0.85)
            .children(
                self.picture
                    .clone()
                    .map(|picture| img(picture).size(px(TILE_ICON)).flex_none()),
            )
    }
}

/// What changed for the desktop, for the taskbars: the screens (a bar per screen again), Explorer
/// started again (its taskbar is back and knows no app bars: both done again), the clock, the
/// look.
pub(super) fn changed(shared: &Shared, changes: &[DeskChange], cx: &mut App) {
    let restarted = changes.contains(&DeskChange::ShellRestarted);
    if restarted || changes.contains(&DeskChange::Screens) {
        arrange(shared, restarted, cx);
    }
    // The new Explorer asked every program for its icons, and its notification area may have
    // been found first: ask again, for Arke's.
    if restarted {
        shell_desk::announce_tray();
    }
    if changes.contains(&DeskChange::Clock) {
        let tasks = shared.borrow().tasks.clone();
        tasks.update(cx, Tasks::tick);
    }
    if changes.contains(&DeskChange::Look) {
        redraw(shared, cx);
    }
}

/// Draws every bar again (the look changed).
pub(super) fn redraw(shared: &Shared, cx: &mut App) {
    let bars: Vec<WindowHandle<Bar>> = shared.borrow().bars.iter().map(|(_, h)| *h).collect();
    for bar in bars {
        let _ = bar.update(cx, |_, window, _| window.refresh());
    }
}

/// A bar for each screen now: kept and moved where its screen still is, closed where it is gone,
/// opened where a screen came. `again`: Explorer started again, so every strip is asked for anew
/// and Windows' taskbar hidden again.
fn arrange(shared: &Shared, again: bool, cx: &mut App) {
    let screens = shell_desk::screens();
    let state = shell_desk::native_taskbar_state();
    // Windows' taskbar is hidden first: until then it keeps its strip, and Arke's would be laid
    // above it.
    {
        let mut taskbars = shared.borrow_mut();
        if (again || !taskbars.native_hidden)
            && let Some(state) = &state
        {
            let was_hidden = taskbars.native_hidden;
            taskbars.native_hidden = shell_desk::hide_native(state);
            // Arke's strips only once Windows' has given its own up: never both at once, which
            // would move the icons in the band between.
            if taskbars.native_hidden && !was_hidden {
                shell_desk::wait_for_native_strip_gone(NATIVE_GONE_WAIT);
                // Kept hidden from now on (once; also when the first hide didn't take, and again
                // after it was given back for want of a bar).
                shell_desk::hold_native_again();
                shell_desk::hold_native_hidden();
            }
        }
    }
    let (tasks, old) = {
        let mut taskbars = shared.borrow_mut();
        (taskbars.tasks.clone(), std::mem::take(&mut taskbars.bars))
    };
    let mut bars = Vec::new();
    for (id, handle) in old {
        if let Some(&screen) = screens.iter().find(|s| s.id == id) {
            let moved = handle.update(cx, |bar, window, cx| bar.move_to(screen, again, window, cx));
            if moved.is_ok() {
                bars.push((id, handle));
            }
        } else {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
    for screen in &screens {
        if bars.iter().any(|(id, _)| *id == screen.id) {
            continue;
        }
        if let Some(handle) = open_bar(*screen, tasks.clone(), cx) {
            bars.push((screen.id, handle));
        }
    }
    let mut taskbars = shared.borrow_mut();
    // No bar of Arke's could be made: Windows' taskbar back at once.
    if bars.is_empty()
        && taskbars.native_hidden
        && let Some(state) = &state
    {
        // Not hidden again by the hook that keeps it hidden.
        shell_desk::let_native_go();
        shell_desk::restore_native(state);
        taskbars.native_hidden = false;
    }
    // The Windows key opens the launcher while Arke's taskbar is shown, Windows' Start without.
    shell_desk::take_start_key(!bars.is_empty());
    note_strips(&bars, cx);
    taskbars.bars = bars;
}

/// How long the bars wait at most for Windows' taskbar to give its strip up.
const NATIVE_GONE_WAIT: Duration = Duration::from_secs(2);

/// Writes down the bars' windows (`platform::desk::taskbar_strips`), so their strips are given
/// back whatever ends this process.
fn note_strips(bars: &[(isize, WindowHandle<Bar>)], cx: &mut App) {
    let Some(file) = shell_desk::taskbar_strips() else {
        return;
    };
    let windows: Vec<String> = bars
        .iter()
        .filter_map(|(_, handle)| handle.read_with(cx, |bar, _| bar.me).ok().flatten())
        .map(|me| me.raw().to_string())
        .collect();
    let written = if windows.is_empty() {
        std::fs::remove_file(&file).or_else(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(err)
            }
        })
    } else {
        std::fs::write(&file, windows.join("\n"))
    };
    if let Err(err) = written {
        log::warn!("taskbar: the bars' strips couldn't be written down: {err}");
    }
}

/// The strip a bar keeps, in physical pixels at `scale`: as thick as Windows' taskbar (read at
/// the primary screen's `primary_scale`), so the work area stays as Windows had it; [`BAR_H`]
/// when Windows' can't be read.
fn bar_thickness(native: Option<i32>, primary_scale: f32, scale: f32) -> i32 {
    let logical = native.map_or(BAR_H, |px| {
        (px as f32 / primary_scale.max(1.)).clamp(32., 72.)
    });
    (logical * scale).round() as i32
}

/// How wide a column bar is (left or right), in logical pixels: Windows' vertical taskbar, with
/// room for the clock's date.
const UPRIGHT_W: f32 = 72.;

/// The platform's edge for the setting's.
const fn platform_edge(edge: TaskbarEdge) -> Edge {
    match edge {
        TaskbarEdge::Bottom => Edge::Bottom,
        TaskbarEdge::Top => Edge::Top,
        TaskbarEdge::Left => Edge::Left,
        TaskbarEdge::Right => Edge::Right,
    }
}

/// The strip `thickness` thick along `edge` of the screen `whole` (left, top, right, bottom).
const fn edge_rect(
    edge: TaskbarEdge,
    whole: (i32, i32, i32, i32),
    thickness: i32,
) -> (i32, i32, i32, i32) {
    let (left, top, right, bottom) = whole;
    match edge {
        TaskbarEdge::Bottom => (left, bottom - thickness, right, bottom),
        TaskbarEdge::Top => (left, top, right, top + thickness),
        TaskbarEdge::Left => (left, top, left + thickness, bottom),
        TaskbarEdge::Right => (right - thickness, top, right, bottom),
    }
}

/// A window of Prostor's, as its own shortcut opens one: this exe started without arguments
/// hands that to the resident Prostor.
fn open_prostor(cx: &App) {
    cx.background_executor()
        .spawn(async {
            let started = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
            });
            if let Err(err) = started {
                log::warn!("taskbar: Prostor's window didn't open: {err}");
            }
        })
        .detach();
}

/// Starts Windows' `program` (found where Windows finds programs by name) with `arguments`, off the
/// UI thread.
fn run_program(program: &'static str, arguments: String, cx: &App) {
    cx.background_executor()
        .spawn(async move {
            if !shell_desk::run_program(program, &arguments) {
                log::warn!("taskbar: {program} didn't start");
            }
        })
        .detach();
}

/// Asks the resident Arke for its launcher (it opens, or closes when open); it may come forward,
/// as the click or the key was the taskbar's. Windows' Start when there is no resident Arke.
fn ask_for_launcher(search: bool, cx: &App) {
    shell_desk::let_others_forward();
    let request = if search {
        crate::instance::Request::LauncherSearch
    } else {
        crate::instance::Request::Launcher
    };
    cx.background_executor()
        .spawn(async move {
            let sent = crate::instance::send(&request, crate::instance::CLIENT_TIMEOUT);
            match sent {
                crate::instance::SendOutcome::Delivered => {}
                // No resident Prostor at all: Windows' Start, or its Search.
                crate::instance::SendOutcome::NoServer => {
                    log::warn!("taskbar: no launcher; Windows' own instead");
                    shell_desk::open_panel(if search { Panel::Search } else { Panel::Start });
                }
                // A slow one may still open its launcher: Windows' Start too would make two.
                crate::instance::SendOutcome::Failed => {
                    log::warn!("taskbar: the launcher didn't answer in time");
                }
            }
        })
        .detach();
}

/// Opens the bar of `screen`.
fn open_bar(screen: Screen, tasks: Entity<Tasks>, cx: &mut App) -> Option<WindowHandle<Bar>> {
    let edge = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .taskbar_edge;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a bar's thickness in pixels, a few dozen"
    )]
    let thickness = if edge.upright() { UPRIGHT_W } else { BAR_H } as i32;
    let (left, top, right, bottom) = edge_rect(edge, screen.whole, thickness);
    let options = WindowOptions {
        // Placed in the screen's own pixels once it is open (`Bar::reserve`).
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(left as f32), px(top as f32)),
            size: size(px((right - left) as f32), px((bottom - top) as f32)),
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
    let handle = cx
        .open_window(options, move |window, cx| {
            let me = crate::shell::window_ref(window);
            cx.new(|cx| Bar::new(screen, me, tasks, cx))
        })
        .inspect_err(|err| log::error!("taskbar: the window didn't open: {err}"))
        .ok()?;
    let _ = handle.update(cx, Bar::reserve);
    // Windows lays out its own taskbar's hiding after it answers: the strip once more after a
    // moment, where the bottom has been given back.
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        let _ = handle.update(cx, Bar::reserve);
    })
    .detach();
    Some(handle)
}

/// What a list's row does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Act {
    /// Bring the window forward.
    Bring(WindowRef),
    /// Close these windows.
    Close(Vec<WindowRef>),
    /// Start the button's app again (a new window).
    Launch(GroupKey),
    /// Open one of Windows' panels.
    Panel(Panel),
    /// Start Task Manager.
    TaskManager,
    /// Open a folder or a shell item by its parsing name.
    Open(String),
    /// Start a program of Windows' by its file name (Disk Cleanup).
    Run(&'static str, String),
    /// A click on a notification area icon, at a point of the screen.
    Tray(TrayIconId, TrayClick, (i32, i32)),
    /// Pin the button's app to the taskbar, or take its pin away.
    TogglePin(GroupKey),
    /// Open a page of Windows' Settings (`ms-settings:`).
    Settings(&'static str),
    /// Put this text on the clipboard.
    Copy(String),
    /// Switch the window that had the keyboard to this keyboard layout.
    Input(isize),
    /// Empty every Recycle Bin, Windows asking first.
    EmptyBin,
    /// Prostor's launcher on its page of searches, as the Search button opens it.
    Search,
    /// The two windows in front side by side.
    SideBySide,
    /// Ask the resident Prostor (its settings, quitting it).
    Ask(Request),
    /// Quitting Prostor, chosen once: its row asks for a second click.
    ArmQuit,
    /// Quitting Prostor, chosen again; armed at this time (a second click sooner is a double
    /// click, not a yes).
    Quit(Instant),
}

/// A row of a list over the taskbar.
#[derive(Clone)]
enum Row {
    Line,
    /// A month, today marked in this one: the clock's calendar, `offset` months from this one.
    Calendar(shell_desk::Month, i32),
    /// A window's live picture, under its title.
    Preview(WindowRef),
    /// A notification area icon's tip, as many lines as its program gave it ("Intel® Driver &
    /// Support Assistant" over "Up to date"); a click is the icon's.
    Tip {
        lines: Vec<SharedString>,
        act: Act,
    },
    Item {
        label: SharedString,
        glyph: Option<Icon>,
        image: Option<Arc<RenderImage>>,
        bold: bool,
        lit: bool,
        act: Act,
        /// A middle click: close the window, as on Windows' thumbnails.
        closes: Option<WindowRef>,
    },
}

/// A list open over the taskbar: a button's windows, a button's menu, or the bar's menu.
/// A notification area icon's tip in its lines: programs break theirs with "\n" or "\r\n"; blank
/// lines and the spaces around each are dropped.
fn tip_lines(tip: &str) -> Vec<SharedString> {
    tip.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| SharedString::from(line.to_owned()))
        .collect()
}

struct List {
    serial: u64,
    /// The button it belongs to (`None`: the bar's own menu).
    of: Option<GroupKey>,
    rows: Vec<Row>,
    /// Opened by a click: stays until a click elsewhere. Else it follows the pointer.
    sticky: bool,
    /// The pointer is over the list.
    over: bool,
    /// Where it opens: over this rectangle (the button), in physical screen pixels.
    over_rect: crate::popup::ScreenRect,
    window: ListWindow,
    group: crate::popup::Group,
    closing: Option<Task<()>>,
    /// The windows' live pictures, made once the list's window is there.
    previews: Previews,
    /// The row lit by the arrow keys (a sticky list has the keyboard).
    key_lit: Option<usize>,
    /// The window that had the keyboard before a sticky list took it: Esc gives it back.
    keyboard_from: Option<WindowRef>,
    _closes_with: Vec<Subscription>,
}

/// Where each button was drawn in its bar's window.
type Drawn = Rc<RefCell<Vec<(GroupKey, Bounds<gpui::Pixels>)>>>;

/// The live pictures of a list's windows, by window.
type Previews = Rc<RefCell<Vec<(WindowRef, shell_desk::Preview)>>>;

/// Where each notification area icon was drawn, in physical screen pixels: left, top, right,
/// bottom.
type TrayPlaces = Rc<RefCell<Vec<(TrayIconId, (i32, i32, i32, i32))>>>;

/// How a notification area icon is drawn now.
struct TrayLook {
    id: TrayIconId,
    image: Option<Arc<RenderImage>>,
    tip: SharedString,
}

/// How a button is drawn now.
struct TileLook {
    key: GroupKey,
    image: Option<Arc<RenderImage>>,
    /// It has windows.
    running: bool,
    /// One of them is in front.
    active: bool,
    /// One of them asks for attention.
    flashing: bool,
}

/// A list's window.
enum ListWindow {
    /// To be opened after this frame.
    Wanted,
    /// Being opened.
    Opening,
    /// Open: it draws [`Bar::list_panel`] until the list is gone.
    Open,
    /// It couldn't be made.
    Failed,
}

/// The taskbar of one screen.
pub(super) struct Bar {
    tasks: Entity<Tasks>,
    screen: Screen,
    me: Option<WindowRef>,
    strip: Option<Strip>,
    /// The edge of the screen the bar keeps (Settings › "Taskbar position").
    edge: TaskbarEdge,
    /// The edge its strip was kept at: another one takes a strip of its own (Windows doesn't
    /// move a strip kept at one edge to another).
    strip_edge: TaskbarEdge,
    /// The window's scale when its strip was kept, to keep it again at another one.
    kept_at: f32,
    /// Above other windows (else behind a window covering the screen).
    on_top: bool,
    /// The window in front when a button was pressed (the press brings the taskbar forward).
    pressed_active: Option<WindowRef>,
    /// A list about to open for the button under the pointer.
    resting: Option<(GroupKey, Task<()>)>,
    /// Files dragged over a button: its window comes forward after [`DRAG_RAISE`].
    drag_resting: Option<(GroupKey, Task<()>)>,
    list: Option<List>,
    /// Where each button was drawn, in this window, for its list to open over it.
    drawn: Drawn,
    /// Where the notification area's icons were drawn.
    tray_places: TrayPlaces,
    /// The notification area icon last clicked: its tip waits until the pointer has left it, as
    /// the program's menu or window is over it now.
    tip_off: Option<TrayIconId>,
    /// Buttons whose program was just started from them, and when: they bounce until a window
    /// shows ([`LAUNCH_BOUNCE`]).
    launching: HashMap<GroupKey, Instant>,
    /// The windows' button places last told to Windows, for minimizing into them.
    told_buttons: Vec<(WindowRef, (i32, i32, i32, i32))>,
    /// The places the programs were last told of (see `tray`).
    told_places: TrayPlaces,
    /// Has the keyboard while a sticky list is open.
    focus: FocusHandle,
    /// The width the buttons had on the last frame (logical pixels; 0 before the first): those
    /// that don't fit are listed under "»".
    tiles_room: Rc<std::cell::Cell<f32>>,
    /// Windows is counting what the Recycle Bins hold (it reads every item; a sleeping disk can
    /// keep it a long while): one count at a time.
    counting_bin: bool,
    _observe: [Subscription; 2],
}

impl Bar {
    fn new(
        screen: Screen,
        me: Option<WindowRef>,
        tasks: Entity<Tasks>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&tasks, |this, tasks, cx| {
            let covered = tasks.read(cx).covered.contains(&this.screen.id);
            timed("keeping the bar on top", || this.keep_on_top(!covered));
            timed("its list again", || this.refresh_list(cx));
            cx.notify();
        });
        // The clock's UTC, and the look, follow Arke's settings.
        let settings = crate::settings::SettingsStore::global(cx);
        let follow_settings = cx.observe(&settings, |_, _, cx| cx.notify());
        Self {
            tasks,
            screen,
            me,
            strip: None,
            edge: crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .taskbar_edge,
            strip_edge: TaskbarEdge::Bottom,
            kept_at: 0.,
            on_top: true,
            pressed_active: None,
            resting: None,
            drag_resting: None,
            list: None,
            drawn: Rc::default(),
            tray_places: Rc::default(),
            tip_off: None,
            launching: HashMap::new(),
            told_buttons: Vec::new(),
            tiles_room: Rc::default(),
            counting_bin: false,
            told_places: Rc::default(),
            focus: cx.focus_handle(),
            _observe: [observe, follow_settings],
        }
    }

    /// Keeps the bar's strip at its edge of the screen, as thick as the bar is at the window's
    /// scale, and puts the window there.
    fn reserve(&mut self, window: &mut Window, _: &mut Context<Self>) {
        let Some(me) = self.me else {
            return;
        };
        let scale = window.scale_factor();
        let primary_scale = shell_desk::screens()
            .iter()
            .find(|s| s.primary)
            .map_or(scale, |s| s.scale);
        // As thick as Windows' taskbar was while shown (written down before it was hidden), so
        // the work area stays as it was and the desktop's icons don't move when it comes back.
        let native = shell_desk::native_taskbar_state()
            .and_then(|saved| shell_desk::saved_thickness(&saved))
            .or_else(shell_desk::native_thickness);
        // A column of buttons is as wide as Windows' vertical taskbar; a row as thick as its own.
        let thickness = if self.edge.upright() {
            (UPRIGHT_W * scale).round() as i32
        } else {
            bar_thickness(native, primary_scale, scale)
        };
        let edge = platform_edge(self.edge);
        // At another edge: the strip given back, and one taken there.
        if self.strip_edge != self.edge {
            self.strip = None;
            self.strip_edge = self.edge;
        }
        if self.strip.is_none() {
            log::info!(
                "taskbar: strip {thickness} px at {edge:?} (Windows' taskbar {native:?} px, scale \
                 {scale})"
            );
        }
        // A strip already kept moves (no gap for maximized windows to grow into meanwhile).
        let kept = if let Some(strip) = &self.strip {
            strip.place(edge, self.screen.whole, thickness)
        } else if let Some((strip, place)) = Strip::keep(me, edge, self.screen.whole, thickness) {
            self.strip = Some(strip);
            Some(place)
        } else {
            None
        };
        let place = kept.unwrap_or_else(|| {
            log::warn!("taskbar: no strip of the screen kept; drawn over its edge");
            edge_rect(self.edge, self.screen.whole, thickness)
        });
        shell_desk::place_bar(me, place);
        // Behind a window covering the screen it stays behind it: placing it put it on top.
        if !self.on_top {
            shell_desk::keep_bar_on_top(me, false);
        }
        // Programs that place their popups by the taskbar find it where Arke's is.
        if self.screen.primary {
            shell_desk::place_tray(place);
        }
        self.kept_at = scale;
    }

    /// The screen moved or changed size (`again`: Explorer started again).
    fn move_to(
        &mut self,
        screen: Screen,
        again: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Its work area changes with the strips kept on it, Arke's own too: only the screen counts.
        let moved = screen.whole != self.screen.whole;
        self.screen = screen;
        // A new Explorer knows no app bars: the strip is asked for anew.
        if again {
            self.strip = None;
        }
        if moved || again {
            self.reserve(window, cx);
        }
    }

    /// Steps behind a window covering the screen, and back above when it is gone.
    fn keep_on_top(&mut self, on_top: bool) {
        if on_top != self.on_top
            && let Some(me) = self.me
        {
            self.on_top = on_top;
            shell_desk::keep_bar_on_top(me, on_top);
        }
    }

    // ---- What the buttons do ----

    /// What was in front when a button was pressed, from Windows itself: the window a click
    /// minimizes when it is that one. (The taskbar's own record misses a click on Prostor's
    /// desktop, which is this process's: a window behind it counted as in front, and its button's
    /// click minimized it instead of bringing it back.)
    fn press(&mut self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // A program's dialog in front counts as its program's window: the click minimizes it.
        self.pressed_active = shell_desk::foreground()
            .filter(|&w| shell_desk::process_of_window(w) != std::process::id())
            .map(|w| self.tasks.read(cx).button_window(w));
    }

    /// A click on a button: its app started when it has no window, its window brought forward or
    /// minimized when it has one, its windows listed when it has several.
    fn click_group(&mut self, key: &GroupKey, window: &mut Window, cx: &mut Context<Self>) {
        let windows: Option<Vec<WindowRef>> = {
            let tasks = self.tasks.read(cx);
            tasks
                .groups
                .iter()
                .find(|g| &g.key == key)
                .map(|group| tasks.windows_of(group).map(|w| w.window).collect())
        };
        let Some(windows) = windows else {
            return;
        };
        if window.modifiers().shift {
            self.launch(key, cx);
            return;
        }
        match windows.as_slice() {
            [] => self.launch(key, cx),
            [only] => {
                let only = *only;
                if self.pressed_active == Some(only) && !shell_desk::is_minimized(only) {
                    shell_desk::minimize(only);
                } else {
                    shell_desk::bring_forward(only);
                }
                self.close_list(cx);
            }
            _ => {
                let open_here = self
                    .list
                    .as_ref()
                    .is_some_and(|l| l.sticky && l.of.as_ref() == Some(key));
                if open_here {
                    self.close_list(cx);
                } else {
                    self.open_windows_list(key, true, window, cx);
                }
            }
        }
    }

    /// Starts the button's app again: its pin's shortcut, else its Store app or its program.
    fn launch(&mut self, key: &GroupKey, cx: &mut Context<Self>) {
        self.close_list(cx);
        let target = {
            let tasks = self.tasks.read(cx);
            tasks
                .groups
                .iter()
                .find(|g| &g.key == key)
                .and_then(|group| {
                    if let Some(pin) = group.pin.and_then(|ix| tasks.pins.get(ix)) {
                        // File Explorer is Prostor on Prostor's taskbar, whatever opens other
                        // programs' folders: Windows may start File Explorer itself from its pin,
                        // past the folder handler (#1281).
                        if groups::is_file_explorer(pin) {
                            return None;
                        }
                        return Some(pin.link.to_string_lossy().into_owned());
                    }
                    tasks.windows_of(group).next().and_then(|w| match &w.app {
                        Some(shell_desk::AppId::Model(id)) if shell_desk::is_model_id(id) => {
                            Some(format!("shell:AppsFolder\\{id}"))
                        }
                        _ => w.program.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    })
                })
        };
        let Some(target) = target else {
            if self.is_file_explorer(key, cx) {
                open_prostor(cx);
            }
            return;
        };
        cx.background_executor()
            .spawn(async move {
                if !shell_desk::open(&target) {
                    log::warn!("taskbar: couldn't start {target}");
                }
            })
            .detach();
        self.bounce(key, cx);
    }

    /// Tells Windows where each window's button is (the screen's physical pixels), as drawn on the
    /// last frame: a window minimized from anywhere (its title bar, Win+Down) goes into its
    /// button on this taskbar and comes back out of it, not to Windows' hidden taskbar.
    fn tell_buttons(&mut self, window: &Window, cx: &App) {
        let scale = window.scale_factor();
        let origin = window.bounds().origin;
        let at = |x: gpui::Pixels, base: gpui::Pixels| {
            ((f32::from(base) + f32::from(x)) * scale).round() as i32
        };
        let tasks = self.tasks.read(cx);
        let mut buttons = Vec::new();
        for (key, bounds) in self.drawn.borrow().iter() {
            let Some(group) = tasks.groups.iter().find(|g| &g.key == key) else {
                continue;
            };
            let place = (
                at(bounds.origin.x, origin.x),
                at(bounds.origin.y, origin.y),
                at(bounds.origin.x + bounds.size.width, origin.x),
                at(bounds.origin.y + bounds.size.height, origin.y),
            );
            buttons.extend(tasks.windows_of(group).map(|w| (w.window, place)));
        }
        if buttons != self.told_buttons {
            shell_desk::set_buttons(self.screen.id, buttons.clone());
            self.told_buttons = buttons;
        }
    }

    /// The button `key` bounces while its program starts; it stops once a window of it shows
    /// (`render`) or after [`LAUNCH_BOUNCE`].
    fn bounce(&mut self, key: &GroupKey, cx: &mut Context<Self>) {
        self.launching.insert(key.clone(), Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LAUNCH_BOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.launching.retain(|_, at| at.elapsed() < LAUNCH_BOUNCE);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether the button `key` is File Explorer's pin.
    fn is_file_explorer(&self, key: &GroupKey, cx: &App) -> bool {
        let tasks = self.tasks.read(cx);
        tasks
            .groups
            .iter()
            .find(|g| &g.key == key)
            .and_then(|g| g.pin)
            .and_then(|ix| tasks.pins.get(ix))
            .is_some_and(groups::is_file_explorer)
    }

    fn run(&mut self, act: Act, cx: &mut Context<Self>) {
        self.tips_give_way(&act);
        match act {
            Act::ArmQuit => {
                self.arm_quit(cx);
                return;
            }
            Act::Quit(at) if at.elapsed() < QUIT_PAUSE => return,
            _ => {}
        }
        // Another keyboard language for the window that had the keyboard (or the one in front),
        // which gets it back, as Windows' language bar does.
        if let Act::Input(layout) = act {
            self.switch_input(layout, cx);
            return;
        }
        // Acts that open nothing give the keyboard back to the window that had it.
        if matches!(act, Act::Copy(_) | Act::TogglePin(_))
            && let Some(window) = self.list.as_ref().and_then(|l| l.keyboard_from)
        {
            shell_desk::bring_forward(window);
        }
        self.close_list(cx);
        match act {
            Act::Bring(window) => shell_desk::bring_forward(window),
            Act::Close(windows) => windows.into_iter().for_each(shell_desk::close),
            Act::Launch(key) => self.launch(&key, cx),
            Act::Panel(panel) => shell_desk::open_panel(panel),
            Act::Tray(id, click, at) => {
                let tasks = self.tasks.read(cx);
                if let Some(entry) = tasks.tray.iter().find(|e| e.icon.id == id) {
                    shell_desk::tray_click(&entry.icon, click, at);
                }
            }
            Act::TaskManager => run_program("taskmgr.exe", String::new(), cx),
            Act::Run(program, arguments) => run_program(program, arguments, cx),
            Act::TogglePin(key) => self
                .tasks
                .update(cx, |tasks, cx| tasks.toggle_pin(&key, cx)),
            Act::Open(target) => {
                cx.background_executor()
                    .spawn(async move {
                        if !shell_desk::open(&target) {
                            log::warn!("taskbar: {target} didn't open");
                        }
                    })
                    .detach();
            }
            Act::Settings(page) => {
                cx.background_executor()
                    .spawn(async move {
                        if !shell_desk::open_uri(page) {
                            log::warn!("taskbar: {page} didn't open");
                        }
                    })
                    .detach();
            }
            Act::Copy(text) => cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)),
            Act::Search => self.open_launcher(true, cx),
            Act::SideBySide => self.side_by_side(cx),
            Act::EmptyBin => {
                let owner = self.me;
                let done = cx
                    .background_executor()
                    .spawn(async move { shell_desk::empty_recycle_bin_asking(owner) });
                cx.spawn(async move |this, cx| {
                    if done.await {
                        // The room it made shows at once, not at the next look at the disk.
                        let _ = this.update(cx, |this, cx| {
                            this.tasks.update(cx, Tasks::look_at_disk);
                        });
                    }
                })
                .detach();
            }
            // Kept in the list above; switched above.
            Act::ArmQuit | Act::Input(_) => {}
            Act::Quit(_) => self.run(Act::Ask(Request::Quit), cx),
            Act::Ask(request) => {
                // Its window comes forward: this process had the click.
                shell_desk::let_others_forward();
                cx.background_executor()
                    .spawn(async move {
                        use crate::instance::{CLIENT_TIMEOUT, SendOutcome, send};
                        let mut sent = send(&request, CLIENT_TIMEOUT);
                        // Its settings with no Prostor running: it is started, then asked again
                        // once it answers.
                        if sent == SendOutcome::NoServer
                            && matches!(request, Request::Settings | Request::Report)
                            && let Ok(exe) = std::env::current_exe()
                            && std::process::Command::new(exe).spawn().is_ok()
                        {
                            for _ in 0..20 {
                                std::thread::sleep(std::time::Duration::from_millis(500));
                                sent = send(&request, CLIENT_TIMEOUT);
                                if sent != SendOutcome::NoServer {
                                    break;
                                }
                            }
                        }
                        if sent != SendOutcome::Delivered {
                            log::warn!("taskbar: Prostor didn't hear {request:?} ({sent:?})");
                        }
                    })
                    .detach();
            }
        }
    }

    /// A click on the clock: this month's calendar over it, the time in UTC and in Windows'
    /// additional clocks, and the ways to Windows' date and time settings. (Windows' own calendar opens from its taskbar's clock,
    /// which is hidden.)
    fn open_calendar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let face = self.tasks.read(cx).clock.clone();
        let mut rows = vec![Row::Calendar(shell_desk::this_month(), 0), Row::Line];
        rows.push(Row::Item {
            label: format!("{}  {}", face.long_date, face.time).into(),
            glyph: None,
            image: None,
            bold: true,
            lit: false,
            act: Act::Copy(format!("{} {}", face.long_date, face.time)),
            closes: None,
        });
        rows.push(Row::Item {
            label: format!("{} {}", t!("taskbar.utc"), face.utc).into(),
            glyph: None,
            image: None,
            bold: false,
            lit: false,
            act: Act::Copy(format!("{} UTC", face.utc)),
            closes: None,
        });
        // Windows' additional clocks (home, the office ashore): set in its Date and Time dialog.
        for other in &face.others {
            rows.push(Row::Item {
                label: format!("{}  {}", other.name, other.time).into(),
                glyph: None,
                image: None,
                bold: false,
                lit: false,
                act: Act::Copy(format!("{} {}", other.time, other.name)),
                closes: None,
            });
        }
        rows.push(Row::Line);
        rows.push(Self::date_time_settings());
        rows.push(Row::Item {
            label: t!("taskbar.other_clocks").into(),
            glyph: Some(Icon::Clock),
            image: None,
            bold: false,
            lit: false,
            // The Date and Time dialog at its "Additional Clocks" page.
            act: Act::Run("control.exe", "timedate.cpl,,1".to_owned()),
            closes: None,
        });
        self.open_list(None, rows, true, Some(window.mouse_position()), window, cx);
    }

    /// A right click on the clock: what is done with the date and the time.
    fn open_clock_menu(
        &mut self,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let face = self.tasks.read(cx).clock.clone();
        let rows = vec![
            Self::date_time_settings(),
            Row::Item {
                label: t!("taskbar.copy_date_time").into(),
                glyph: Some(Icon::Copy),
                image: None,
                bold: false,
                lit: false,
                act: Act::Copy(format!("{} {}", face.long_date, face.time)),
                closes: None,
            },
            Row::Item {
                label: t!("taskbar.copy_utc").into(),
                glyph: Some(Icon::Copy),
                image: None,
                bold: false,
                lit: false,
                act: Act::Copy(format!("{} UTC", face.utc)),
                closes: None,
            },
        ];
        self.open_list(None, rows, true, Some(at), window, cx);
    }

    /// The clock's calendar `by` months on (back when negative).
    fn turn_calendar(&mut self, by: i32, cx: &mut Context<Self>) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        for row in &mut list.rows {
            if let Row::Calendar(month, offset) = row {
                *offset += by;
                *month = shell_desk::month(*offset);
            }
        }
        cx.notify();
    }

    /// A month: its name with the buttons to the month before and after, the days' names, the
    /// weeks, today marked.
    fn calendar(month: &shell_desk::Month, offset: i32, cx: &mut Context<Self>) -> AnyElement {
        let turn = |id: &'static str, glyph: Icon, by: i32, cx: &mut Context<Self>| {
            div()
                .id(id)
                .w(theme::s_32())
                .h(theme::s_32())
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_8())
                .hover(|d| d.bg(theme::row_hover()))
                .child(
                    gpui::svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(theme::text()),
                )
                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    this.turn_calendar(by, cx);
                }))
        };
        let cell = |text: String, today: bool| {
            div()
                .w(theme::s_32())
                .h(theme::s_32())
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::R_FULL)
                .when(today, |d| {
                    d.bg(theme::signal())
                        .text_color(theme::on_signal())
                        .font_weight(theme::FW_STRONG)
                })
                .child(text)
        };
        let weeks = month
            .cells
            .chunks(7)
            .filter(|week| week.iter().any(Option::is_some))
            .map(|week| {
                div().flex().children(week.iter().map(|day| match day {
                    Some(n) => cell(n.to_string(), *n == month.today),
                    None => cell(String::new(), false),
                }))
            });
        div()
            .px(theme::s_12())
            .py(theme::s_8())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .text_size(theme::fs_13())
            .child(
                div()
                    .pb(theme::s_4())
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(theme::FW_STRONG)
                            .child(month.title.clone()),
                    )
                    .children((offset != 0).then(|| {
                        // Back to this month.
                        div()
                            .id("calendar-today")
                            .px(theme::s_8())
                            .h(theme::s_32())
                            .flex()
                            .items_center()
                            .rounded(theme::r_8())
                            .text_color(theme::signal())
                            .hover(|d| d.bg(theme::row_hover()))
                            .child(t!("taskbar.today").to_string())
                            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                                this.turn_calendar(-offset, cx);
                            }))
                    }))
                    .child(turn("calendar-back", Icon::ArrowLeft, -1, cx))
                    .child(turn("calendar-on", Icon::ArrowRight, 1, cx)),
            )
            .child(
                div()
                    .flex()
                    .text_color(theme::text_muted())
                    .children(month.weekdays.iter().map(|w| cell(w.clone(), false))),
            )
            .children(weeks)
            .into_any_element()
    }

    /// The row to Windows' date and time settings.
    fn date_time_settings() -> Row {
        Row::Item {
            label: t!("taskbar.date_time_settings").into(),
            glyph: Some(Icon::Settings),
            image: None,
            bold: false,
            lit: false,
            act: Act::Settings("ms-settings:dateandtime"),
            closes: None,
        }
    }

    /// The Start button: the launcher.
    fn open_launcher(&mut self, search: bool, cx: &mut Context<Self>) {
        self.close_list(cx);
        ask_for_launcher(search, cx);
    }

    /// "Side by side": the window in front on the left half of its screen, the one before it on
    /// the right half. Pressed again while they are still there: both back as they were.
    fn side_by_side(&mut self, cx: &mut Context<Self>) {
        if shell_desk::put_back_laid() {
            return;
        }
        // The two windows used last that are the taskbar's (a launcher or a tool window that was
        // in front is no window to lay out), then the others on the taskbar, not minimized.
        let picked: Vec<WindowRef> = {
            let tasks = self.tasks.read(cx);
            let usable = |w: &WindowRef| {
                tasks
                    .windows
                    .iter()
                    .any(|t| t.window == *w && !shell_desk::is_minimized(t.window))
            };
            let mut picked: Vec<WindowRef> = tasks.recent.iter().copied().filter(usable).collect();
            for t in &tasks.windows {
                if picked.len() >= 2 {
                    break;
                }
                if !picked.contains(&t.window) && usable(&t.window) {
                    picked.push(t.window);
                }
            }
            picked.truncate(2);
            picked
        };
        let mut recent = picked.into_iter();
        if let Some(front) = recent.next() {
            shell_desk::snap(front, Half::Left);
            if let Some(behind) = recent.next() {
                shell_desk::snap(behind, Half::Right);
                shell_desk::bring_forward(behind);
            }
            shell_desk::bring_forward(front);
        }
    }

    // ---- Lists over the buttons ----

    /// The pointer came onto a button or left it.
    fn hover_group(
        &mut self,
        key: &GroupKey,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !hovered {
            if self.resting.as_ref().is_some_and(|(k, _)| k == key) {
                self.resting = None;
            }
            self.close_soon(cx);
            return;
        }
        if let Some(list) = self.list.as_mut() {
            if list.of.as_ref() == Some(key) {
                list.closing = None;
                return;
            }
            if list.sticky {
                return;
            }
        }
        let has_windows = {
            let tasks = self.tasks.read(cx);
            tasks
                .groups
                .iter()
                .find(|g| &g.key == key)
                .is_some_and(|g| !g.windows.is_empty())
        };
        if !has_windows {
            return;
        }
        let rest_key = key.clone();
        let handle = window.window_handle();
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_OPEN).await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.resting = None;
                    this.open_windows_list(&rest_key, false, window, cx);
                });
            });
        });
        self.resting = Some((key.clone(), wait));
    }

    /// Closes a list opened by resting the pointer, a little after the pointer left it, unless
    /// the pointer came back onto it or its button.
    fn close_soon(&mut self, cx: &mut Context<Self>) {
        let Some(list) = self.list.as_mut().filter(|l| !l.sticky) else {
            return;
        };
        let serial = list.serial;
        list.closing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_CLOSE).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .list
                    .as_ref()
                    .is_some_and(|l| l.serial == serial && !l.over && !l.sticky)
                {
                    this.close_list(cx);
                }
            });
        }));
    }

    /// Lists the windows of the button `key` over it.
    fn open_windows_list(
        &mut self,
        key: &GroupKey,
        sticky: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.windows_rows(key, cx);
        if rows.is_empty() {
            return;
        }
        self.open_list(Some(key.clone()), rows, sticky, None, window, cx);
    }

    fn windows_rows(&self, key: &GroupKey, cx: &App) -> Vec<Row> {
        let tasks = self.tasks.read(cx);
        let Some(group) = tasks.groups.iter().find(|g| &g.key == key) else {
            return Vec::new();
        };
        let image = tasks.icon(key);
        // A pinned program not running: its name, as Windows' tip says it (a click starts it).
        if group.windows.is_empty() {
            return vec![Row::Item {
                label: tasks.name_of(group).into(),
                glyph: image.is_none().then_some(Icon::Window),
                image,
                bold: false,
                lit: false,
                act: Act::Launch(key.clone()),
                closes: None,
            }];
        }
        // Pictures of the windows while they fit one above another; titles only past that.
        let previews = group.windows.len() <= PREVIEWS_UP_TO;
        tasks
            .windows_of(group)
            .flat_map(|w| {
                let title = Row::Item {
                    label: if w.title.is_empty() {
                        tasks.name_of(group).into()
                    } else {
                        w.title.clone().into()
                    },
                    glyph: image.is_none().then_some(Icon::Window),
                    image: image.clone(),
                    bold: false,
                    lit: tasks.active == Some(w.window),
                    act: Act::Bring(w.window),
                    closes: Some(w.window),
                };
                std::iter::once(title).chain(previews.then_some(Row::Preview(w.window)))
            })
            .collect()
    }

    /// The button's menu from the keyboard (Win+Alt+number): over the button, as a right click
    /// on it opens it.
    fn open_group_menu_by_keys(
        &mut self,
        key: &GroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self
            .drawn
            .borrow()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, b)| b.center());
        if let Some(at) = at {
            self.open_group_menu(key, at, window, cx);
        }
    }

    /// A button's menu: its app started again, its windows closed.
    fn open_group_menu(
        &mut self,
        key: &GroupKey,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = {
            let tasks = self.tasks.read(cx);
            let Some(group) = tasks.groups.iter().find(|g| &g.key == key) else {
                return;
            };
            let windows: Vec<WindowRef> = tasks.windows_of(group).map(|w| w.window).collect();
            let image = tasks.icon(key);
            let mut rows = vec![Row::Item {
                label: tasks.name_of(group).into(),
                glyph: image.is_none().then_some(Icon::Open),
                image,
                bold: true,
                lit: false,
                act: Act::Launch(key.clone()),
                closes: None,
            }];
            // A pinned button can be unpinned; an app's can be pinned (a window whose program
            // couldn't be read can't).
            let pinned = group.pin.is_some();
            if pinned || matches!(key, GroupKey::App(_)) {
                rows.push(Row::Item {
                    label: if pinned {
                        t!("taskbar.unpin")
                    } else {
                        t!("taskbar.pin")
                    }
                    .into(),
                    glyph: Some(Icon::Pin),
                    image: None,
                    bold: false,
                    lit: false,
                    act: Act::TogglePin(key.clone()),
                    closes: None,
                });
            }
            if !windows.is_empty() {
                rows.push(Row::Line);
                let label = if windows.len() == 1 {
                    t!("taskbar.close_window")
                } else {
                    t!("taskbar.close_all_windows")
                };
                rows.push(Row::Item {
                    label: label.into(),
                    glyph: Some(Icon::WinClose),
                    image: None,
                    bold: false,
                    lit: false,
                    act: Act::Close(windows),
                    closes: None,
                });
            }
            rows
        };
        self.open_list(Some(key.clone()), rows, true, Some(at), window, cx);
    }

    /// The bar's own menu (a right click on its empty part).
    fn open_bar_menu(
        &mut self,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = vec![
            Row::Item {
                label: t!("taskbar.task_manager").into(),
                glyph: Some(Icon::Bolt),
                image: None,
                bold: false,
                lit: false,
                act: Act::TaskManager,
                closes: None,
            },
            Row::Item {
                label: t!("taskbar.task_view").into(),
                glyph: Some(Icon::Workspaces),
                image: None,
                bold: false,
                lit: false,
                act: Act::Panel(Panel::TaskView),
                closes: None,
            },
            Row::Line,
            Row::Item {
                label: t!("taskbar.show_desktop").into(),
                glyph: Some(Icon::KfDesktop),
                image: None,
                bold: false,
                lit: false,
                act: Act::Panel(Panel::ShowDesktop),
                closes: None,
            },
            Row::Line,
            Row::Item {
                label: t!("taskbar.prostor_settings").into(),
                glyph: Some(Icon::Settings),
                image: None,
                bold: false,
                lit: false,
                act: Act::Ask(Request::Settings),
                closes: None,
            },
            Row::Item {
                label: t!("report.title").into(),
                glyph: Some(Icon::Info),
                image: None,
                bold: false,
                lit: false,
                act: Act::Ask(Request::Report),
                closes: None,
            },
            Row::Item {
                label: t!("taskbar.quit_prostor").into(),
                glyph: Some(Icon::WinClose),
                image: None,
                bold: false,
                lit: false,
                act: Act::ArmQuit,
                closes: None,
            },
        ];
        self.open_list(None, rows, true, Some(at), window, cx);
    }

    /// Opens a list: over the button `of` (or at `at`, a right click), sticky or following the
    /// pointer.
    fn open_list(
        &mut self,
        of: Option<GroupKey>,
        rows: Vec<Row>,
        sticky: bool,
        at: Option<gpui::Point<gpui::Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_list(cx);
        // A list about to open for a resting pointer gives way to this one.
        self.resting = None;
        let scale = window.scale_factor();
        let origin = window.bounds().origin;
        let to_screen = |x: f32, y: f32| {
            (
                (f32::from(origin.x) * scale + x * scale).round() as i32,
                (f32::from(origin.y) * scale + y * scale).round() as i32,
            )
        };
        let button = of.as_ref().and_then(|key| {
            self.drawn
                .borrow()
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, b)| *b)
        });
        let size = window.bounds().size;
        let over_rect = match (at, button) {
            // Across the bar at the pointer: a list opens off the bar's inner side, whichever edge
            // it keeps.
            (Some(at), _) if self.edge.upright() => {
                let (x, y) = to_screen(0., f32::from(at.y));
                let w = (f32::from(size.width) * scale).round() as i32;
                crate::popup::ScreenRect::new(x, y, w, 1)
            }
            (Some(at), _) => {
                let (x, y) = to_screen(f32::from(at.x), 0.);
                let h = (f32::from(size.height) * scale).round() as i32;
                crate::popup::ScreenRect::new(x, y, 1, h)
            }
            (None, Some(b)) => {
                let (x, y) = to_screen(f32::from(b.origin.x), f32::from(b.origin.y));
                let (w, h) = (
                    (f32::from(b.size.width) * scale).round() as i32,
                    (f32::from(b.size.height) * scale).round() as i32,
                );
                crate::popup::ScreenRect::new(x, y, w, h)
            }
            (None, None) => return,
        };
        // A sticky list takes the keyboard, so a click anywhere else closes it.
        let mut keyboard_from = None;
        let closes_with = if sticky {
            keyboard_from = shell_desk::foreground()
                .filter(|&w| shell_desk::process_of_window(w) != std::process::id());
            if let Some(me) = self.me {
                shell_desk::take_keyboard(me);
            }
            window.focus(&self.focus, cx);
            crate::popup::close_with_window(window, cx, |this, _, cx| this.close_list(cx))
        } else {
            Vec::new()
        };
        self.list = Some(List {
            serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            of,
            rows,
            sticky,
            over: false,
            over_rect,
            window: ListWindow::Wanted,
            group: crate::popup::Group::default(),
            closing: None,
            previews: Rc::default(),
            key_lit: None,
            keyboard_from,
            _closes_with: closes_with,
        });
        cx.notify();
    }

    fn close_list(&mut self, cx: &mut Context<Self>) {
        if let Some(list) = self.list.take() {
            list.group.refresh(cx);
            cx.notify();
        }
    }

    /// The bar's menu's Quit chosen once: its row asks for a second click.
    fn arm_quit(&mut self, cx: &mut Context<Self>) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        for row in &mut list.rows {
            if let Row::Item { label, act, .. } = row
                && matches!(act, Act::ArmQuit)
            {
                *label = t!("taskbar.quit_confirm").into();
                *act = Act::Quit(Instant::now());
            }
        }
        cx.notify();
    }

    /// A key while a sticky list has the keyboard: Esc closes it (the window that had the
    /// keyboard gets it back), the arrows light a row, Enter or Space chooses it.
    fn list_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.list.as_mut().filter(|l| l.sticky) else {
            return;
        };
        let choosable: Vec<usize> = list
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, Row::Item { .. } | Row::Preview(_)))
            .map(|(ix, _)| ix)
            .collect();
        let at = list
            .key_lit
            .and_then(|lit| choosable.iter().position(|&ix| ix == lit));
        match event.keystroke.key.as_str() {
            "escape" => {
                let back = list.keyboard_from;
                self.close_list(cx);
                if let Some(window) = back {
                    shell_desk::bring_forward(window);
                }
            }
            "down" | "up" | "home" | "end" if !choosable.is_empty() => {
                let end = choosable.len() - 1;
                let next = match (event.keystroke.key.as_str(), at) {
                    ("down", Some(at)) => (at + 1).min(end),
                    ("up", Some(at)) => at.saturating_sub(1),
                    ("up" | "end", _) => end,
                    _ => 0,
                };
                list.key_lit = choosable.get(next).copied();
                cx.notify();
            }
            "enter" | "space" if !event.is_held => {
                let center = (
                    i32::midpoint(list.over_rect.left, list.over_rect.right),
                    list.over_rect.top,
                );
                let act = match list.key_lit.and_then(|ix| list.rows.get(ix)) {
                    Some(Row::Item { act, .. }) => match act {
                        Act::Tray(id, how, _) => Some(Act::Tray(*id, *how, center)),
                        other => Some(other.clone()),
                    },
                    Some(Row::Preview(source)) => Some(Act::Bring(*source)),
                    _ => None,
                };
                if let Some(act) = act {
                    self.run(act, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The windows of the open list's button changed (one came, went or was renamed): its rows
    /// again.
    fn refresh_list(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self
            .list
            .as_ref()
            .filter(|l| {
                l.rows.iter().any(|r| {
                    matches!(
                        r,
                        Row::Item {
                            act: Act::Bring(_),
                            ..
                        }
                    )
                })
            })
            .and_then(|l| l.of.clone())
        else {
            return;
        };
        let rows = self.windows_rows(&key, cx);
        // Its last window gone: the list of its windows goes too (not the pinned program's name).
        let windowless = !rows.iter().any(|r| {
            matches!(
                r,
                Row::Item {
                    act: Act::Bring(_),
                    ..
                }
            )
        });
        if windowless {
            self.close_list(cx);
        } else if let Some(list) = self.list.as_mut() {
            list.rows = rows;
            // A window that went takes its picture with it.
            let rows = &list.rows;
            list.previews
                .borrow_mut()
                .retain(|(w, _)| rows.iter().any(|r| matches!(r, Row::Preview(p) if p == w)));
            list.group.refresh(cx);
        }
    }

    /// Opens the list's window after this frame, as a popup draws as it opens.
    fn sync_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        if !matches!(list.window, ListWindow::Wanted) {
            return;
        }
        list.window = ListWindow::Opening;
        let serial = list.serial;
        // Off the bar's inner side: above or below a row bar (the popup picks the side with
        // room), beside a column one.
        let anchor = match self.edge {
            TaskbarEdge::Bottom | TaskbarEdge::Top => crate::popup::Anchor::Below {
                control: list.over_rect,
                align_right: false,
            },
            TaskbarEdge::Left => crate::popup::Anchor::At(list.over_rect.right, list.over_rect.top),
            TaskbarEdge::Right => crate::popup::Anchor::At(list.over_rect.left, list.over_rect.top),
        };
        let group = list.group.clone();
        let owner = window.window_handle();
        let this = cx.weak_entity();
        App::defer(cx, move |cx| {
            let content: crate::popup::Content = {
                let this = this.clone();
                Rc::new(move |max_h, window, cx| {
                    let popup = crate::shell::window_ref(window);
                    this.update(cx, |this, cx| this.list_panel(serial, max_h, popup, cx))
                        .ok()
                        .flatten()
                })
            };
            let dismiss: crate::popup::Dismiss = {
                let this = this.clone();
                Rc::new(move |cx| {
                    let _ = this.update(cx, Self::close_list);
                })
            };
            let state = crate::popup::open(owner, anchor, &group, content, dismiss, true, cx);
            let _ = this.update(cx, |this, cx| {
                let Some(list) = this.list.as_mut().filter(|l| l.serial == serial) else {
                    return;
                };
                if state.is_some() {
                    list.window = ListWindow::Open;
                    return;
                }
                // No window for it: nothing shows, so nothing keeps the keyboard either.
                list.window = ListWindow::Failed;
                let back = list.keyboard_from;
                this.close_list(cx);
                if let Some(window) = back {
                    shell_desk::bring_forward(window);
                }
            });
        });
    }

    /// The open list's panel, as the desktop's menus are drawn. Fades in.
    fn list_panel(
        &mut self,
        serial: u64,
        max_h: gpui::Pixels,
        popup: Option<WindowRef>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let list = self.list.as_ref().filter(|l| l.serial == serial)?;
        // The windows' pictures, drawn into the list's window once it is there.
        if let Some(popup) = popup {
            let mut previews = list.previews.borrow_mut();
            for row in &list.rows {
                if let Row::Preview(source) = row
                    && !previews.iter().any(|(w, _)| w == source)
                    && let Some(preview) = shell_desk::Preview::new(popup, *source)
                {
                    previews.push((*source, preview));
                }
            }
        }
        let marks = list.rows.iter().any(|r| match r {
            Row::Item { glyph, image, .. } => glyph.is_some() || image.is_some(),
            Row::Line | Row::Preview(_) | Row::Calendar(..) | Row::Tip { .. } => false,
        });
        let previews = Rc::clone(&list.previews);
        let rows: Vec<AnyElement> = list
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                Self::list_row(row, ix, marks, list.key_lit == Some(ix), &previews, cx)
            })
            .collect();
        Some(
            div()
                .id("taskbar-list")
                .occlude()
                .min_w(theme::scaled_px(220.))
                .max_w(theme::scaled_px(420.))
                .max_h(max_h)
                .flex()
                .flex_col()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .text_color(theme::text())
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if let Some(list) = this.list.as_mut() {
                        list.over = *hovered;
                        if *hovered {
                            list.closing = None;
                        }
                    }
                    if !*hovered {
                        this.close_soon(cx);
                    }
                }))
                .child(
                    div()
                        .id("taskbar-list-rows")
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(rows),
                )
                .with_animation(
                    gpui::ElementId::Name(format!("taskbar-list-{serial}").into()),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    fn list_row(
        row: &Row,
        ix: usize,
        marks: bool,
        keyed: bool,
        previews: &Previews,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            Row::Preview(source) => {
                let (source, previews) = (*source, Rc::clone(previews));
                div()
                    .id(("taskbar-list-preview", ix))
                    .mx(theme::s_8())
                    .mb(theme::s_6())
                    .w(px(PREVIEW_W))
                    .h(px(PREVIEW_H))
                    .rounded(theme::r_8())
                    .bg(theme::wash())
                    .child(
                        gpui::canvas(
                            move |bounds, window, _| {
                                let scale = window.scale_factor();
                                let at = |v: gpui::Pixels| (f32::from(v) * scale).round() as i32;
                                let room = (
                                    at(bounds.origin.x),
                                    at(bounds.origin.y),
                                    at(bounds.origin.x + bounds.size.width),
                                    at(bounds.origin.y + bounds.size.height),
                                );
                                if let Some((_, preview)) =
                                    previews.borrow().iter().find(|(w, _)| *w == source)
                                {
                                    let place = preview
                                        .source_size()
                                        .map(|size| shell_desk::fit_preview(size, room));
                                    preview.show(place);
                                }
                            },
                            |_, (), _, _| {},
                        )
                        .size_full(),
                    )
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                        this.run(Act::Bring(source), cx);
                    }))
                    .into_any_element()
            }
            Row::Calendar(month, offset) => Self::calendar(month, *offset, cx),
            Row::Line => div()
                .h(px(1.))
                .my(theme::s_4())
                .mx(theme::s_8())
                .bg(theme::line())
                .into_any_element(),
            Row::Item { .. } => Self::item_row(row, ix, marks, keyed, cx),
            Row::Tip { lines, act } => Self::tip_row(lines, act, ix, cx),
        }
    }

    /// A tip's lines, each whole: wrapped where one is longer than the list is wide, never cut.
    fn tip_row(lines: &[SharedString], act: &Act, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let act = act.clone();
        div()
            .id(("taskbar-list-tip", ix))
            .mx(theme::menu_inset())
            .px(theme::s_8())
            .py(theme::s_4())
            .flex()
            .flex_col()
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .children(lines.iter().cloned())
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                let act = match &act {
                    Act::Tray(id, how, _) => Act::Tray(
                        *id,
                        *how,
                        crate::popup::to_screen(window, window.mouse_position()),
                    ),
                    other => other.clone(),
                };
                this.run(act, cx);
            }))
            .into_any_element()
    }

    /// A list's row that does something: its click, and the right click of a notification area
    /// icon's row, the middle click of a window's.
    fn item_row(
        row: &Row,
        ix: usize,
        marks: bool,
        keyed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Row::Item {
            label,
            glyph,
            image,
            bold,
            lit,
            act,
            closes,
        } = row
        else {
            return div().into_any_element();
        };
        let act_of_row = act.clone();
        let act = act.clone();
        let mut r = MenuRow::new(("taskbar-list-row", ix), label.clone())
            .marks(marks)
            .bold(*bold)
            .highlighted(*lit || keyed)
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                let act = match &act {
                    // A notification area icon's program opens its window or menu by
                    // the pointer.
                    Act::Tray(id, how, _) => Act::Tray(
                        *id,
                        *how,
                        crate::popup::to_screen(window, window.mouse_position()),
                    ),
                    other => other.clone(),
                };
                this.run(act, cx);
            }));
        r = match (image, glyph) {
            (Some(image), _) => {
                r.icon_element(img(Arc::clone(image)).size(theme::icon()).flex_none())
            }
            (None, Some(glyph)) => r.icon(*glyph),
            (None, None) => r,
        };
        let closes = *closes;
        // A window's row, over its picture: its close button, as on Windows' thumbnails (Artur:
        // the preview had no ✕). Its click is its own, not the row's (bring the window).
        if let Some(window) = closes {
            r = r.child(
                crate::components::IconButton::new(
                    ("taskbar-list-close", ix),
                    Icon::Close,
                    t!("taskbar.close_window"),
                )
                .size(crate::components::IconButtonSize::Small)
                .quiet()
                .tooltip(crate::workspace::tooltip(t!("taskbar.close_window")))
                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.run(Act::Close(vec![window]), cx);
                })),
            );
        }
        // A notification area icon listed under "^" has its program's menu on a right
        // click too, as on the bar.
        let tray = match act_of_row {
            Act::Tray(id, ..) => Some(id),
            _ => None,
        };
        r.into_div()
            .when_some(tray, |d, id| {
                d.on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _: &gpui::MouseUpEvent, window, cx| {
                            let at = crate::popup::to_screen(window, window.mouse_position());
                            this.run(Act::Tray(id, TrayClick::Right, at), cx);
                            cx.stop_propagation();
                        }),
                    )
            })
            .when_some(closes, |d, window| {
                d.on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| {
                        this.run(Act::Close(vec![window]), cx);
                    }),
                )
            })
            .into_any_element()
    }

    // ---- Drawing ----

    /// The Start button: Arke's launcher (Windows' Start when the resident Arke isn't there to
    /// show it), Windows' Start button menu on a right click (Win+X).
    fn start(cx: &mut Context<Self>) -> AnyElement {
        Self::tool("taskbar-start", cx)
            .w(px(TILE_W))
            .child(crate::brand::taskbar_mark(px(TILE_ICON)))
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| this.open_launcher(false, cx)))
            // Windows opens a menu when the right button comes up: opened on the press, the
            // release (over the bar, or over the menu just drawn there) closed it again now and
            // then. The press only stays here.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                    this.run(Act::Panel(Panel::StartButtonMenu), cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// Search: Prostor's launcher, which finds programs, settings and files (Windows' Search when
    /// the resident Prostor isn't there to show it, as for Start).
    fn search(upright: bool, cx: &mut Context<Self>) -> AnyElement {
        if upright {
            // A column has no room for the box: its magnifier alone, as Windows' vertical bar.
            return Self::tool("taskbar-search", cx)
                .w(px(TILE_W))
                .child(
                    gpui::svg()
                        .path(Icon::Search.path())
                        .size(theme::icon())
                        .text_color(theme::text()),
                )
                .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                    let tip = t!("taskbar.search").into();
                    this.hover_tool("search", tip, Act::Search, *hovered, window, cx);
                }))
                .on_click(
                    cx.listener(|this, _: &gpui::ClickEvent, _, cx| this.open_launcher(true, cx)),
                )
                .into_any_element();
        }
        div()
            .id("taskbar-search")
            .h(tile_h() - px(8.))
            .w(px(176.))
            .mx(theme::s_4())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::R_FULL)
            .bg(theme::surface())
            .border_1()
            .border_color(theme::line())
            .text_color(theme::text_muted())
            .text_size(theme::fs_13())
            .hover(|s| s.bg(theme::card()))
            .child(
                gpui::svg()
                    .path(Icon::Search.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(t!("taskbar.search").to_string())
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| this.open_launcher(true, cx)))
            .into_any_element()
    }

    /// A plain tool of the bar: rounded, lit under the pointer.
    fn tool(id: impl Into<gpui::ElementId>, _: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .h(tile_h())
            .flex()
            .items_center()
            .justify_center()
            .gap(theme::s_6())
            .rounded(theme::r_8())
            .hover(|s| s.bg(theme::wash()))
            .active(|s| s.bg(theme::wash_strong()))
    }

    /// The programs' buttons, as many as the room holds and "»" for the others; the room is
    /// measured on each frame for the next.
    fn programs(&self, looks: Vec<TileLook>, cx: &mut Context<Self>) -> AnyElement {
        // As many buttons as the room holds; the others under "»" at the end.
        let upright = self.edge.upright();
        let room = self.tiles_room.get();
        // A row of buttons as wide as a button each; a column of them as tall as one.
        let step = if upright { f32::from(tile_h()) } else { TILE_W };
        let fit = if room > 0. {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a small positive count of buttons"
            )]
            let fit = ((room + 2.) / (step + 2.)).floor().max(1.) as usize;
            fit
        } else {
            usize::MAX
        };
        let mut looks = looks;
        let hidden: Vec<TileLook> = if looks.len() > fit {
            looks.split_off(fit - 1)
        } else {
            Vec::new()
        };
        let mut tiles: Vec<AnyElement> = looks
            .into_iter()
            .enumerate()
            .map(|(ix, look)| self.tile(ix, look, cx))
            .collect();
        if !hidden.is_empty() {
            tiles.push(self.more_tiles(hidden, cx));
        }
        let room_cell = Rc::clone(&self.tiles_room);
        div()
            .relative()
            .flex_1()
            .flex()
            .items_center()
            .gap(theme::s_2())
            .overflow_hidden()
            .map(|d| {
                if upright {
                    d.min_h_0().w_full().flex_col()
                } else {
                    d.min_w_0().h_full()
                }
            })
            // A shortcut or a program dropped among the buttons is pinned, as on Windows' taskbar.
            .drag_over::<gpui::ExternalPaths>(|style, paths, _, _| {
                if paths.paths().iter().any(|p| shell_desk::pinnable(p)) {
                    style.bg(theme::wash())
                } else {
                    style
                }
            })
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                let pins: Vec<PathBuf> = paths
                    .paths()
                    .iter()
                    .filter(|p| shell_desk::pinnable(p))
                    .cloned()
                    .collect();
                if !pins.is_empty() {
                    this.tasks.update(cx, |_, cx| Tasks::pin_files(pins, cx));
                }
            }))
            // The room the buttons have, for the next frame's count.
            .child(
                gpui::canvas(
                    move |bounds, window, _| {
                        let room = f32::from(if upright {
                            bounds.size.height
                        } else {
                            bounds.size.width
                        });
                        if (room_cell.get() - room).abs() > 0.5 {
                            room_cell.set(room);
                            window.refresh();
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(tiles)
            .into_any_element()
    }

    /// "»": the buttons that don't fit on the bar, listed (a click brings a program's last window
    /// forward, or starts a pinned one).
    fn more_tiles(&self, hidden: Vec<TileLook>, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<Row> = {
            let tasks = self.tasks.read(cx);
            hidden
                .into_iter()
                .filter_map(|look| {
                    let group = tasks.groups.iter().find(|g| g.key == look.key)?;
                    let act = tasks
                        .windows_of(group)
                        .last()
                        .map_or_else(|| Act::Launch(look.key.clone()), |w| Act::Bring(w.window));
                    Some(Row::Item {
                        label: tasks.name_of(group).into(),
                        glyph: look.image.is_none().then_some(Icon::Window),
                        image: look.image,
                        bold: false,
                        lit: look.active,
                        act,
                        closes: None,
                    })
                })
                .collect()
        };
        Self::tool("taskbar-more-tiles", cx)
            .w(px(TILE_W))
            .child(
                gpui::svg()
                    .path(Icon::ChevronRight.path())
                    .size(theme::icon())
                    .text_color(theme::text()),
            )
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                let at = window.mouse_position();
                this.open_list(None, rows.clone(), true, Some(at), window, cx);
            }))
            .into_any_element()
    }

    /// A button's icon (hopping while its program starts, as on macOS's Dock) and the line under
    /// it (a dot when the program runs, a line growing from it on a spring for the window in
    /// front).
    fn tile_marks(
        &self,
        ix: usize,
        key: &GroupKey,
        image: Option<Arc<RenderImage>>,
        running: bool,
        active: bool,
    ) -> (AnyElement, AnyElement) {
        let icon: AnyElement = match image {
            Some(image) => img(image)
                .size(px(TILE_ICON))
                .flex_none()
                .into_any_element(),
            None => gpui::svg()
                .path(Icon::Window.path())
                .size(px(TILE_ICON))
                .flex_none()
                .text_color(theme::text_muted())
                .into_any_element(),
        };
        let moving = crate::motion::enabled();
        // Starting: the icon hops, as on macOS's Dock.
        let icon = if moving && !running && self.launching.contains_key(key) {
            div()
                .flex_none()
                .child(icon)
                .with_animation(
                    ("taskbar-hop", ix),
                    gpui::Animation::new(HOP).repeat(),
                    |el, t| el.top(px(-HOP_UP * 4. * t * (1. - t))),
                )
                .into_any_element()
        } else {
            icon
        };
        let indicator = div()
            .absolute()
            .bottom(px(2.))
            .h(px(3.))
            .rounded(theme::R_FULL)
            .when(running, |d| {
                d.w(px(if active { 16. } else { 6. })).bg(if active {
                    theme::signal()
                } else {
                    theme::text_subtle()
                })
            });
        // The window in front: its line grows from the dot, on a spring.
        let indicator = if moving && running && active {
            indicator
                .with_animation(("taskbar-front", ix), crate::motion::enter(), |el, t| {
                    el.w(px(10.0f32.mul_add(t, 6.)))
                })
                .into_any_element()
        } else {
            indicator.into_any_element()
        };
        (icon, indicator)
    }

    /// An app's button: its icon, a short line under it while it has windows (long and in the
    /// accent while one is in front), a warm wash while one asks for attention.
    fn tile(&self, ix: usize, look: TileLook, cx: &mut Context<Self>) -> AnyElement {
        let TileLook {
            key,
            image,
            running,
            active,
            flashing,
        } = look;
        let open_here = self
            .list
            .as_ref()
            .is_some_and(|l| l.of.as_ref() == Some(&key));
        let picture = image.clone();
        let (icon, indicator) = self.tile_marks(ix, &key, image, running, active);
        let drawn = Rc::clone(&self.drawn);
        let measured_key = key.clone();
        // A button of a pin or an app is moved by dragging it onto another, as on Windows'
        // taskbar (the captain: they couldn't be).
        let movable = groups::order_key(&key).is_some();
        let (moving, landing) = (
            ButtonDrag {
                key: key.clone(),
                picture,
            },
            key.clone(),
        );
        let (click_key, hover_key, menu_key, middle_key, drag_key) =
            (key.clone(), key.clone(), key.clone(), key.clone(), key);
        div()
            .id(("taskbar-app", ix))
            .relative()
            .w(px(TILE_W))
            .h(tile_h())
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .when(active || open_here, |d| {
                d.bg(theme::card()).border_1().border_color(theme::line())
            })
            .when(flashing, |d| d.bg(theme::signal_wash()))
            .hover(|s| s.bg(theme::wash()))
            .child(icon)
            .child(indicator)
            .child(
                gpui::canvas(
                    move |bounds, _, _| {
                        let mut drawn = drawn.borrow_mut();
                        drawn.retain(|(k, _)| k != &measured_key);
                        drawn.push((measured_key.clone(), bounds));
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                this.click_group(&click_key, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _, _, cx| this.launch(&middle_key, cx)),
            )
            // Windows opens a menu when the right button comes up: opened on the press, the
            // release (over the bar, or over the menu just drawn there) closed it again now and
            // then. The press only stays here.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseUpEvent, window, cx| {
                    this.open_group_menu(&menu_key, event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                this.hover_group(&hover_key, *hovered, window, cx);
            }))
            .on_drag_move(cx.listener(
                move |this, e: &gpui::DragMoveEvent<gpui::ExternalPaths>, _, cx| {
                    let over = e.bounds.contains(&e.event.position);
                    this.files_over(&drag_key, over, cx);
                },
            ))
            .when(movable, |d| {
                d.on_drag(moving, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    // Where it would go: this button's place, its edge lit.
                    .drag_over::<ButtonDrag>(|style, _, _, _| {
                        style.border_1().border_color(theme::signal()).bg(theme::wash())
                    })
                    .on_drop(cx.listener(move |this, dragged: &ButtonDrag, _, cx| {
                        this.close_list(cx);
                        let from = dragged.key.clone();
                        this.tasks
                            .update(cx, |tasks, cx| tasks.move_button(&from, &landing, cx));
                    }))
            })
            .into_any_element()
    }

    /// Files from another program are dragged over the button `key` (or left it): after
    /// [`DRAG_RAISE`] its window comes forward, so they can be dropped into it.
    fn files_over(&mut self, key: &GroupKey, over: bool, cx: &mut Context<Self>) {
        let resting_here = self.drag_resting.as_ref().is_some_and(|(k, _)| k == key);
        if !over {
            if resting_here {
                self.drag_resting = None;
            }
            return;
        }
        if resting_here {
            return;
        }
        let window = {
            let tasks = self.tasks.read(cx);
            tasks
                .groups
                .iter()
                .find(|g| &g.key == key)
                .and_then(|g| tasks.windows_of(g).last().map(|w| w.window))
        };
        let Some(window) = window else {
            return;
        };
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAG_RAISE).await;
            let _ = this.update(cx, |this, cx| {
                this.drag_resting = None;
                // Not when the files left the bar meanwhile, or were dropped (the button heard
                // nothing more of them).
                if cx.has_active_drag() {
                    shell_desk::bring_forward(window);
                }
            });
        });
        self.drag_resting = Some((key.clone(), wait));
    }

    /// "Side by side": the two windows used last, each on half of the screen.
    fn halves(upright: bool, cx: &mut Context<Self>) -> AnyElement {
        Self::tool("taskbar-side-by-side", cx)
            .px(theme::s_8())
            .text_size(theme::fs_12())
            .child(
                gpui::svg()
                    .path(Icon::Split.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            // A column has room for the picture only: the words are its tip.
            .when(!upright, |d| d.child(t!("taskbar.side_by_side").to_string()))
            .when(upright, |d| {
                d.on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                    let tip = t!("taskbar.side_by_side").into();
                    this.hover_tool("side-by-side", tip, Act::SideBySide, *hovered, window, cx);
                }))
            })
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| this.side_by_side(cx)))
            .into_any_element()
    }

    /// Quick settings (Windows': network, sound and the rest), showing the network and the sound
    /// as they are: a cable, Wi-Fi or a mobile network (marked when it doesn't reach the
    /// internet), or none; the speakers, or muted.
    /// The keyboard language of the window in front (ENG, RUS), with two or more set up: a click
    /// lists them to switch, as Windows' language bar does; Win+Space and Alt+Shift still work.
    /// No tip of its own: Windows shows its own as the language changes, and the two came
    /// together.
    fn input_indicator(input: &Input, upright: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let current = input.current()?;
        Some(
            Self::tool("taskbar-input", cx)
                .px(theme::s_8())
                .when(upright, |d| d.px(theme::s_2()))
                .text_size(theme::fs_13())
                .child(current.short.clone())
                .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                    this.open_input_list(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// A list about to open for a resting pointer (a tip) gives way to what was chosen: it would
    /// come over the program's menu a click on its icon opens, and that icon's tip waits for the
    /// pointer to leave it.
    fn tips_give_way(&mut self, act: &Act) {
        self.resting = None;
        if let Act::Tray(id, ..) = act {
            self.tip_off = Some(*id);
        }
    }

    /// Switches the window that had the keyboard (else the one in front) to `layout`; it gets the
    /// keyboard back.
    fn switch_input(&mut self, layout: isize, cx: &mut Context<Self>) {
        let target = self
            .list
            .as_ref()
            .and_then(|l| l.keyboard_from)
            .or_else(|| self.tasks.read(cx).active);
        self.close_list(cx);
        shell_desk::switch_input(layout, target);
        if let Some(target) = target {
            shell_desk::bring_forward(target);
        }
    }

    /// The keyboard languages set up, the current one lit, and Windows' language settings.
    fn open_input_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.tasks.read(cx).input.clone();
        let current = input.current().map(|l| l.layout);
        let mut rows: Vec<Row> = input
            .languages
            .iter()
            .map(|language| Row::Item {
                label: format!("{}   {}", language.short, language.name).into(),
                glyph: None,
                image: None,
                bold: Some(language.layout) == current,
                lit: Some(language.layout) == current,
                act: Act::Input(language.layout),
                closes: None,
            })
            .collect();
        rows.push(Row::Line);
        rows.push(Row::Item {
            label: t!("taskbar.input_settings").into(),
            glyph: Some(Icon::Settings),
            image: None,
            bold: false,
            lit: false,
            act: Act::Settings("ms-settings:regionlanguage"),
            closes: None,
        });
        self.open_list(None, rows, true, Some(window.mouse_position()), window, cx);
    }

    /// What the network and the sound say when the pointer rests on them, as Windows' own tips:
    /// the network's name and whether it reaches the internet, the volume or that it is off.
    fn status_tips(status: &Status) -> (SharedString, SharedString) {
        let network_tip: SharedString = {
            let reach = match status.reach {
                Some(Reach::Internet) => t!("taskbar.tip_internet"),
                Some(Reach::Local) => t!("taskbar.tip_local"),
                _ => t!("taskbar.tip_offline"),
            };
            match &status.network {
                Some(name) if status.reach != Some(Reach::None) => format!("{name} — {reach}"),
                _ => reach.into_owned(),
            }
            .into()
        };
        let sound_tip: SharedString = match status.volume {
            Some(v) if !v.muted => {
                let percent = (v.level * 100.).round() as u32;
                t!("taskbar.tip_volume", percent = percent)
                    .into_owned()
                    .into()
            }
            _ => t!("taskbar.tip_muted").into_owned().into(),
        };
        (network_tip, sound_tip)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the network, the sound and the battery in order, each with its flyout and tip"
    )]
    fn quick_settings(status: Status, cx: &mut Context<Self>) -> AnyElement {
        let network = match (status.reach, status.medium) {
            (Some(Reach::None), _) => Some(Icon::NetOff),
            (_, Some(Medium::Wireless)) => Some(Icon::NetWifi),
            (_, Some(Medium::Cellular)) => Some(Icon::NetCell),
            // A cable, or a network with no gateway (a ship's own network, say).
            (_, Some(Medium::Wired)) | (Some(_), None) => Some(Icon::NetWired),
            (None, None) => None,
        };
        let limited = status.reach == Some(Reach::Local) && network != Some(Icon::NetOff);
        // No speakers at all shows as silence, as Windows shows it.
        let sound = match status.volume {
            Some(v) if !v.muted && v.level > 0. => Some(Icon::Volume),
            Some(_) => Some(Icon::VolumeMuted),
            None => status.reach.is_some().then_some(Icon::VolumeMuted),
        };
        let (network_tip, sound_tip) = Self::status_tips(&status);
        let glyph = |glyph: Icon| {
            gpui::svg()
                .path(glyph.path())
                .size(theme::icon())
                .flex_none()
                .text_color(theme::text())
        };
        // Windows 10 has a flyout for each (its Win+A is the action center): a click on the
        // network or the sound opens that one, as on its own taskbar.
        let own_flyouts = shell_desk::windows_10();
        Self::tool("taskbar-quick-settings", cx)
            .px(theme::s_8())
            .gap(theme::s_8())
            .when_some(network, |d, network| {
                d.child(
                    div()
                        .id("taskbar-network")
                        .relative()
                        .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                            let tip = network_tip.clone();
                            this.hover_tool(
                                "network",
                                tip,
                                Act::Panel(Panel::QuickSettings),
                                *hovered,
                                window,
                                cx,
                            );
                        }))
                        .when(own_flyouts, |d| {
                            d.on_click(|_, _, cx| {
                                cx.stop_propagation();
                                cx.background_executor()
                                    .spawn(async {
                                        shell_desk::open_uri("ms-availablenetworks:");
                                    })
                                    .detach();
                            })
                        })
                        .child(glyph(network))
                        // No internet, only the local network: a dot, as Windows marks it.
                        .when(limited, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .right(px(-3.))
                                    .bottom(px(-2.))
                                    .size(px(7.))
                                    .rounded(theme::R_FULL)
                                    .bg(theme::signal())
                                    .border_1()
                                    .border_color(theme::frame_solid()),
                            )
                        }),
                )
            })
            .when_some(sound, |d, sound| {
                d.child(
                    div()
                        .id("taskbar-sound")
                        .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                            let tip = sound_tip.clone();
                            this.hover_tool(
                                "sound",
                                tip,
                                Act::Panel(Panel::QuickSettings),
                                *hovered,
                                window,
                                cx,
                            );
                        }))
                        .when(own_flyouts, |d| {
                            d.on_click(|_, _, cx| {
                                cx.stop_propagation();
                                cx.background_executor()
                                    .spawn(async {
                                        shell_desk::open_volume_flyout();
                                    })
                                    .detach();
                            })
                        })
                        .child(glyph(sound)),
                )
            })
            .when_some(status.battery, |d, battery| {
                d.child(Self::battery(battery, cx))
            })
            .when(
                network.is_none() && sound.is_none() && status.battery.is_none(),
                |d| d.child(glyph(Icon::Settings)),
            )
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                this.run(Act::Panel(Panel::QuickSettings), cx);
            }))
            .into_any_element()
    }

    /// A laptop's battery, as Windows' taskbar draws it: its outline filled as far as it is
    /// charged (red when low and not plugged in), a bolt beside it on the charger.
    fn battery(battery: shell_desk::Battery, cx: &mut Context<Self>) -> AnyElement {
        let low = battery.percent <= 20 && !battery.plugged;
        let tip: SharedString = if battery.plugged {
            t!("taskbar.tip_battery_plugged", percent = battery.percent)
        } else {
            t!("taskbar.tip_battery", percent = battery.percent)
        }
        .into_owned()
        .into();
        let full = (f32::from(battery.percent) / 100.).clamp(0.08, 1.);
        div()
            .id("taskbar-battery")
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                this.hover_tool(
                    "battery",
                    tip.clone(),
                    Act::Panel(Panel::QuickSettings),
                    *hovered,
                    window,
                    cx,
                );
            }))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(1.))
            .child(
                div()
                    .w(px(19.))
                    .h(px(10.))
                    .p(px(1.5))
                    .rounded(px(2.5))
                    .border_1()
                    .border_color(theme::text())
                    .child(
                        div()
                            .h_full()
                            .rounded(px(1.))
                            .bg(if low { theme::danger() } else { theme::text() })
                            .w(gpui::relative(full)),
                    ),
            )
            .child(div().w(px(1.5)).h(px(4.)).rounded(px(1.)).bg(theme::text()))
            .when(battery.plugged, |d| {
                d.child(
                    gpui::svg()
                        .path(Icon::Bolt.path())
                        .size(px(12.))
                        .flex_none()
                        .text_color(theme::text()),
                )
            })
            .into_any_element()
    }

    /// The clock: the time and date as Windows writes them; UTC beside them when chosen (under
    /// them in a column bar).
    fn clock(face: &ClockFace, utc: bool, upright: bool, cx: &mut Context<Self>) -> AnyElement {
        Self::tool("taskbar-clock", cx)
            .px(theme::s_8())
            .gap(theme::s_12())
            .when(upright, |d| {
                d.flex_col_reverse()
                    .h_auto()
                    .py(theme::s_4())
                    .gap(theme::s_2())
                    .px(theme::s_2())
            })
            .when(utc, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .map(|d| if upright { d.items_center() } else { d.items_end() })
                        .text_color(theme::text_muted())
                        .text_size(theme::fs_12())
                        .child(t!("taskbar.utc").to_string())
                        .child(face.utc.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .map(|d| if upright { d.items_center() } else { d.items_end() })
                    .child(
                        div()
                            .text_size(theme::fs_13())
                            .font_weight(theme::FW_STRONG)
                            .child(face.time.clone()),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(face.date.clone()),
                    ),
            )
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                this.open_calendar(window, cx);
            }))
            // Windows opens a menu when the right button comes up: opened on the press, the
            // release (over the bar, or over the menu just drawn there) closed it again now and
            // then. The press only stays here.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    this.open_clock_menu(event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// The notification area: the programs' icons, the first [`TRAY_INLINE`] on the bar and the
    /// rest listed under "^".
    fn tray(&self, looks: Vec<TrayLook>, cx: &mut Context<Self>) -> AnyElement {
        self.tray_places.borrow_mut().clear();
        let mut looks = looks.into_iter();
        let shown: Vec<TrayLook> = looks.by_ref().take(TRAY_INLINE).collect();
        let rest: Vec<TrayLook> = looks.collect();
        let more = (!rest.is_empty()).then(|| {
            let rows: Vec<Row> = rest
                .into_iter()
                .map(|look| Row::Item {
                    // A row is one line high: the tip's first line, the program's name.
                    label: tip_lines(&look.tip).into_iter().next().unwrap_or_default(),
                    glyph: look.image.is_none().then_some(Icon::Tray),
                    image: look.image,
                    bold: false,
                    lit: false,
                    act: Act::Tray(look.id, TrayClick::Left, (0, 0)),
                    closes: None,
                })
                .collect();
            Self::tool("taskbar-tray-more", cx)
                .w(px(TRAY_W))
                .child(
                    gpui::svg()
                        .path(Icon::ArrowUp.path())
                        .size(theme::icon())
                        .text_color(theme::text()),
                )
                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                    let at = window.mouse_position();
                    this.open_list(None, rows.clone(), true, Some(at), window, cx);
                }))
                .into_any_element()
        });
        // Painted after the icons, which noted their places as they were laid out: the programs
        // are told at once where their icons are (`Shell_NotifyIconGetRect`), not only at the
        // bar's next redraw, which may not come before a program asks.
        let places = Rc::clone(&self.tray_places);
        let told = Rc::clone(&self.told_places);
        let primary = self.screen.primary;
        let tell = gpui::canvas(
            |_, _, _| {},
            move |_, (), _, _| {
                let now = places.borrow().clone();
                if primary && *told.borrow() != now {
                    told.replace(now.clone());
                    shell_desk::place_icons(now);
                }
            },
        )
        .size_0();
        let upright = self.edge.upright();
        div()
            .flex()
            .items_center()
            // A column bar: two icons a row, as Windows' vertical taskbar lays them.
            .when(upright, |d| d.flex_wrap().justify_center().w(px(TRAY_W * 2.)))
            .children(more)
            .children(
                shown
                    .into_iter()
                    .enumerate()
                    .map(|(ix, look)| self.tray_icon(ix, look, cx)),
            )
            .child(tell)
            .into_any_element()
    }

    /// One icon of the notification area: clicks go to its program as Windows' would send them,
    /// resting on it shows its tip.
    fn tray_icon(&self, ix: usize, look: TrayLook, cx: &mut Context<Self>) -> AnyElement {
        let TrayLook { id, image, tip } = look;
        let places = Rc::clone(&self.tray_places);
        let picture: AnyElement = match image {
            Some(image) => img(image)
                .size(px(TRAY_ICON))
                .flex_none()
                .into_any_element(),
            None => gpui::svg()
                .path(Icon::Tray.path())
                .size(px(TRAY_ICON))
                .text_color(theme::text_muted())
                .into_any_element(),
        };
        let at_pointer = |window: &Window| crate::popup::to_screen(window, window.mouse_position());
        Self::tool(("taskbar-tray", ix), cx)
            .w(px(TRAY_W))
            .relative()
            .child(picture)
            .child(
                gpui::canvas(
                    move |bounds, window, _| {
                        let scale = window.scale_factor();
                        let origin = window.bounds().origin;
                        let edge = |v: f32, o: gpui::Pixels| ((f32::from(o) + v) * scale).round() as i32;
                        places.borrow_mut().push((
                            id,
                            (
                                edge(f32::from(bounds.origin.x), origin.x),
                                edge(f32::from(bounds.origin.y), origin.y),
                                edge(f32::from(bounds.origin.x + bounds.size.width), origin.x),
                                edge(f32::from(bounds.origin.y + bounds.size.height), origin.y),
                            ),
                        ));
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                let how = if event.click_count() >= 2 {
                    TrayClick::Double
                } else {
                    TrayClick::Left
                };
                this.run(Act::Tray(id, how, at_pointer(window)), cx);
            }))
            // The program's own menu, not the bar's.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            // The release too stays the icon's: the bar's own menu (opened on a right release
            // anywhere on it) would come over the program's and close it.
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, _: &gpui::MouseUpEvent, window, cx| {
                    this.run(Act::Tray(id, TrayClick::Right, at_pointer(window)), cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _: &gpui::MouseUpEvent, window, cx| {
                    this.run(Act::Tray(id, TrayClick::Middle, at_pointer(window)), cx);
                    cx.stop_propagation();
                }),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                this.hover_tray(id, &tip, *hovered, window, cx);
            }))
            .into_any_element()
    }

    /// The pointer rests on a tool of a column bar that shows no words: what it is, beside it after
    /// a moment.
    fn hover_tool(
        &mut self,
        tool: &'static str,
        tip: SharedString,
        act: Act,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = GroupKey::Tool(tool);
        if !hovered {
            if self.resting.as_ref().is_some_and(|(k, _)| *k == key) {
                self.resting = None;
            }
            self.close_soon(cx);
            return;
        }
        if self.list.as_ref().is_some_and(|l| l.sticky) {
            return;
        }
        let rows = vec![Row::Item {
            label: tip,
            glyph: None,
            image: None,
            bold: false,
            lit: false,
            act,
            closes: None,
        }];
        let handle = window.window_handle();
        let rest_key = key.clone();
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_OPEN).await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.resting = None;
                    let at = window.mouse_position();
                    this.open_list(Some(rest_key), rows, false, Some(at), window, cx);
                });
            });
        });
        self.resting = Some((key, wait));
    }

    /// The pointer rests on a notification area icon: its tip over it after a moment.
    fn hover_tray(
        &mut self,
        id: TrayIconId,
        tip: &SharedString,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = GroupKey::Tray(id);
        if !hovered {
            if self.resting.as_ref().is_some_and(|(k, _)| *k == key) {
                self.resting = None;
            }
            if self.tip_off == Some(id) {
                self.tip_off = None;
            }
            self.close_soon(cx);
            return;
        }
        let lines = tip_lines(tip);
        if lines.is_empty()
            || self.tip_off == Some(id)
            || self.list.as_ref().is_some_and(|l| l.sticky)
        {
            return;
        }
        let rows = vec![Row::Tip {
            lines,
            act: Act::Tray(id, TrayClick::Left, (0, 0)),
        }];
        let handle = window.window_handle();
        let rest_key = key.clone();
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_OPEN).await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.resting = None;
                    let at = window.mouse_position();
                    this.open_list(Some(rest_key), rows, false, Some(at), window, cx);
                });
            });
        });
        self.resting = Some((key, wait));
    }

    /// The system drive short of room: its icon with a warning dot; a click lists how much is
    /// left, the drive, and Windows' Disk Cleanup.
    fn low_disk(root: PathBuf, free: u64, total: u64, cx: &mut Context<Self>) -> AnyElement {
        let drive = root.to_string_lossy().trim_end_matches('\\').to_owned();
        let rows = vec![
            Row::Item {
                label: t!(
                    "taskbar.low_disk_detail",
                    drive = drive,
                    free = arke_core::format::format_size(free),
                    total = arke_core::format::format_size(total)
                )
                .into(),
                glyph: Some(Icon::Drive),
                image: None,
                bold: true,
                lit: false,
                act: Act::Open(root.to_string_lossy().into_owned()),
                closes: None,
            },
            Row::Line,
            // What the bins hold is counted once the list is open (Windows reads every item).
            Row::Item {
                label: t!("taskbar.empty_bin").into(),
                glyph: Some(Icon::Trash),
                image: None,
                bold: false,
                lit: false,
                act: Act::EmptyBin,
                closes: None,
            },
            Row::Item {
                label: t!("taskbar.disk_cleanup").into(),
                glyph: Some(Icon::Drive),
                image: None,
                bold: false,
                lit: false,
                act: Act::Run("cleanmgr.exe", format!("/d {drive}")),
                closes: None,
            },
        ];
        Self::tool("taskbar-low-disk", cx)
            .w(px(TRAY_W + 6.))
            .relative()
            .child(
                gpui::svg()
                    .path(Icon::Drive.path())
                    .size(theme::icon())
                    .text_color(theme::text()),
            )
            .child(
                div()
                    .absolute()
                    .top(px(9.))
                    .right(px(6.))
                    .size(px(7.))
                    .rounded(theme::R_FULL)
                    .bg(theme::danger())
                    .border_1()
                    .border_color(theme::frame_solid()),
            )
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                let at = window.mouse_position();
                this.open_list(None, rows.clone(), true, Some(at), window, cx);
                this.count_bin(cx);
            }))
            .into_any_element()
    }

    /// Puts what the Recycle Bins hold on the open list's "Empty Recycle Bin" row, once Windows
    /// has counted it, or that they are empty.
    fn count_bin(&mut self, cx: &mut Context<Self>) {
        if self.counting_bin {
            return;
        }
        self.counting_bin = true;
        let serial = self.list.as_ref().map(|l| l.serial);
        let counted = cx
            .background_executor()
            .spawn(async { shell_desk::recycle_bin_holds() });
        cx.spawn(async move |this, cx| {
            let counted = counted.await;
            let _ = this.update(cx, |this, cx| {
                this.counting_bin = false;
                let Some((bytes, items)) = counted else {
                    return;
                };
                let Some(list) = this.list.as_mut().filter(|l| Some(l.serial) == serial) else {
                    return;
                };
                // The row stays where it is (a key may have lit it): only its words change.
                let label: SharedString = if items == 0 {
                    t!("taskbar.bin_empty").into()
                } else {
                    t!(
                        "taskbar.empty_bin_holds",
                        size = arke_core::format::format_size(bytes)
                    )
                    .into()
                };
                for row in &mut list.rows {
                    if let Row::Item {
                        label: shown,
                        act: Act::EmptyBin,
                        ..
                    } = row
                    {
                        *shown = label.clone();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Notifications (Windows').
    fn notifications(cx: &mut Context<Self>) -> AnyElement {
        Self::tool("taskbar-notifications", cx)
            .w(px(36.))
            .child(
                gpui::svg()
                    .path(Icon::Bell.path())
                    .size(theme::icon())
                    .text_color(theme::text()),
            )
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                this.run(Act::Panel(Panel::Notifications), cx);
            }))
            .into_any_element()
    }

    /// The thin edge at the far end that shows the desktop, as Windows' has.
    fn desktop_edge(upright: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("taskbar-show-desktop")
            .map(|d| {
                if upright {
                    d.w_full().h(px(8.)).mt(theme::s_4()).border_t_1()
                } else {
                    d.h_full().w(px(8.)).ml(theme::s_4()).border_l_1()
                }
            })
            .border_color(theme::line())
            .hover(|s| s.bg(theme::wash()))
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                this.run(Act::Panel(Panel::ShowDesktop), cx);
            }))
            .into_any_element()
    }
}

impl Render for Bar {
    #[expect(
        clippy::too_many_lines,
        reason = "the bar's parts in order, each its own function"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Moved to a screen at another scale (or its scale changed): the strip again, as thick
        // as the bar is there.
        if (window.scale_factor() - self.kept_at).abs() > 0.01 {
            cx.defer_in(window, Self::reserve);
        }
        // Moved to another edge in Settings: the strip there, the buttons the new way.
        let edge = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .taskbar_edge;
        if edge != self.edge {
            log::info!("taskbar: to the {edge:?} edge (was {:?})", self.edge);
            self.edge = edge;
            self.tiles_room.set(0.);
            self.close_list(cx);
            cx.defer_in(window, Self::reserve);
        }
        let upright = self.edge.upright();
        // A column's buttons are as tall as a full bar's.
        let bar_h = if upright {
            BAR_H
        } else {
            f32::from(window.bounds().size.height)
        };
        TILE.with(|t| t.set(tile_height(bar_h)));
        // The icons read for the pixels they cover here.
        let icon_px = (TILE_ICON * window.scale_factor()).round() as u32;
        if self.tasks.read(cx).icon_px() < icon_px {
            let tasks = self.tasks.clone();
            cx.defer(move |cx| tasks.update(cx, |tasks, cx| tasks.icons_at(icon_px, cx)));
        }
        self.sync_list(window, cx);
        let utc = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .taskbar_utc;
        let (looks, tray, status, face, low_disk, input) = {
            let tasks = self.tasks.read(cx);
            let looks: Vec<TileLook> = tasks
                .groups
                .iter()
                .map(|group| TileLook {
                    key: group.key.clone(),
                    image: tasks.icon(&group.key),
                    running: !group.windows.is_empty(),
                    active: tasks.is_active(group),
                    flashing: tasks.is_flashing(group),
                })
                .collect();
            let tray: Vec<TrayLook> = if self.screen.primary {
                tasks
                    .tray
                    .iter()
                    .filter(|entry| !entry.icon.hidden)
                    .map(|entry| TrayLook {
                        id: entry.icon.id,
                        image: entry.image.clone(),
                        tip: entry.icon.tip.clone().into(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            (
                looks,
                tray,
                tasks.status.clone(),
                tasks.clock.clone(),
                tasks.low_disk.clone(),
                if self.screen.primary {
                    tasks.input.clone()
                } else {
                    Input::default()
                },
            )
        };
        self.tell_buttons(window, cx);
        // A program whose window showed stops bouncing.
        self.launching.retain(|key, at| {
            at.elapsed() < LAUNCH_BOUNCE && !looks.iter().any(|l| &l.key == key && l.running)
        });
        div()
            .id("taskbar")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::list_key))
            .size_full()
            .flex()
            .items_center()
            .gap(theme::s_2())
            .bg(theme::frame_solid())
            // The line on the side toward the screen.
            .map(|d| match self.edge {
                TaskbarEdge::Bottom => d.pl(theme::s_8()).border_t_1(),
                TaskbarEdge::Top => d.pl(theme::s_8()).border_b_1(),
                TaskbarEdge::Left => d.flex_col().pt(theme::s_8()).border_r_1(),
                TaskbarEdge::Right => d.flex_col().pt(theme::s_8()).border_l_1(),
            })
            .border_color(theme::line())
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            // On the release, as Windows opens menus (see the buttons').
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    this.open_bar_menu(event.position, window, cx);
                }),
            )
            .child(Self::start(cx))
            .child(Self::search(upright, cx))
            .child(self.programs(looks, cx))
            .children(low_disk.map(|(root, free, total)| Self::low_disk(root, free, total, cx)))
            .child(Self::halves(upright, cx))
            .child(self.tray(tray, cx))
            .children(Self::input_indicator(&input, upright, cx))
            .child(Self::quick_settings(status, cx))
            .child(Self::clock(&face, utc, upright, cx))
            .child(Self::notifications(cx))
            .child(Self::desktop_edge(upright, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Intel's assistant gives two lines; Windows breaks tips at "\r\n" too.
    #[test]
    fn a_tray_tip_keeps_every_line() {
        assert_eq!(
            tip_lines("Intel® Driver & Support Assistant\nUp to date"),
            ["Intel® Driver & Support Assistant", "Up to date"]
        );
        assert_eq!(
            tip_lines(" Volume: 40%\r\n\r\nSpeakers "),
            ["Volume: 40%", "Speakers"]
        );
        assert!(tip_lines(" \n ").is_empty());
    }

    #[test]
    fn tiles_fit_a_bar_as_thin_as_windows_10s() {
        assert!((tile_height(48.) - TILE_H).abs() < f32::EPSILON);
        assert!((tile_height(40.) - 34.).abs() < f32::EPSILON);
        assert!((tile_height(20.) - 24.).abs() < f32::EPSILON);
    }

    #[test]
    fn a_bar_is_as_thick_as_windows_taskbar_on_every_screen() {
        // Windows 10's taskbar at 100 % and at 125 %.
        assert_eq!(bar_thickness(Some(40), 1.0, 1.0), 40);
        assert_eq!(bar_thickness(Some(50), 1.25, 1.25), 50);
        // A second screen at 100 % beside a primary one at 125 %.
        assert_eq!(bar_thickness(Some(50), 1.25, 1.0), 40);
        // Windows' unreadable: Prostor's own height.
        assert_eq!(bar_thickness(None, 1.0, 1.5), 72);
        // A taskbar made very thin or very thick by hand stays usable.
        assert_eq!(bar_thickness(Some(10), 1.0, 1.0), 32);
    }
}
