//! What every taskbar shows, kept in one place for all screens: the windows (heard through the
//! shell's hook, read again only for what changed), the pins, the window in front, the windows
//! asking for attention, the apps' icons, the clock, the keyboard language, and the screens a
//! window covers whole.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use arke_core::thumbs::Thumbnail;
use gpui::{Context, RenderImage, Task};

use super::groups::{Group, GroupKey, groups};
use crate::platform::desk::{
    self as shell_desk, AppId, ClockFace, InputLanguage, Pin, Status, TaskEvent, TaskWindow,
    TrayIcon, TrayIconId,
};
use crate::platform::types::WindowRef;

/// How long after a failed read a button's icon is asked for again.
const ICON_RETRY: Duration = Duration::from_secs(30);

/// How long windows coming and going are gathered before the list is read again.
const RESCAN_PAUSE: Duration = Duration::from_millis(80);

/// How long a window not on the list isn't asked about again ([`Tasks::unheard`]).
const UNKNOWN_AGAIN: Duration = Duration::from_secs(2);

/// How often the list of windows is read whatever was heard ([`Tasks::follow_list`]).
const LIST_AGAIN: Duration = Duration::from_secs(5);

/// How often the window in front is checked for covering its screen (a film going full screen
/// fires no event of the shell's).
const COVER_CHECK: Duration = Duration::from_millis(500);

/// How often the pins' folder is looked at for pins Windows added or took away.
const PINS_CHECK: Duration = Duration::from_secs(10);

/// How often the network's reach and the sound are read for the quick settings button.
const STATUS_CHECK: Duration = Duration::from_secs(2);

/// How often the keyboard language of the window in front is read: Alt+Shift shows on the bar at
/// once, as on Windows' own. A cheap read (no window is asked).
const INPUT_CHECK: Duration = Duration::from_millis(250);

/// After the keyboard language may have changed ([`Tasks::input_soon`]), the waits between the
/// reads of it.
const INPUT_SETTLE: [Duration; 3] = [
    Duration::from_millis(30),
    Duration::from_millis(90),
    Duration::from_millis(250),
];

/// The languages set up are read again every this many [`INPUT_CHECK`]s (and at once when the
/// window in front has one not among them).
const LANGUAGES_AGAIN: u32 = 40;

/// How often the system drive's free room is looked at.
const DISK_CHECK: Duration = Duration::from_mins(5);

/// The system drive is short of room under this many bytes free, or under this share of it
/// (Windows' updates alone want several gigabytes).
const LOW_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const LOW_PERCENT: u64 = 10;

/// How many windows used last are remembered (for "Side by side").
const RECENT: usize = 8;

/// What every taskbar shows.
pub(super) struct Tasks {
    /// The taskbar's own process: its windows are never on it.
    own: u32,
    pub(super) pins: Vec<Pin>,
    /// The windows, in the order they came.
    pub(super) windows: Vec<TaskWindow>,
    pub(super) groups: Vec<Group>,
    /// The order the user dragged the buttons into ([`super::groups::order_key`]s), kept in
    /// [`order_file`].
    order: Vec<String>,
    /// The window in front (the taskbar's own aside: a click on it leaves this as it was).
    pub(super) active: Option<WindowRef>,
    /// The windows used last, the one in front first.
    pub(super) recent: Vec<WindowRef>,
    /// The network's reach and the sound.
    pub(super) status: Status,
    /// The notification area's icons, in the order they came.
    pub(super) tray: Vec<TrayEntry>,
    /// The system drive, when it is short of room: its root, free and total bytes.
    pub(super) low_disk: Option<(PathBuf, u64, u64)>,
    /// Looks at the disk started, and the one whose answer is shown: an answer older than the one
    /// shown (a slow look started before the bin was emptied) is dropped.
    disk_looks: (u64, u64),
    /// Windows asking for attention, until they come to the front.
    pub(super) flashing: HashSet<WindowRef>,
    icons: HashMap<GroupKey, Arc<RenderImage>>,
    /// The icons' side as read, in physical pixels: the side a bar draws them at, the largest when
    /// bars are at different scales ([`Self::icons_at`]), so they are drawn 1:1, as sharp as
    /// Windows' own (a picture the GPU shrinks loses its edges). 0 until a bar says.
    icon_px: u32,
    asked: HashSet<GroupKey>,
    /// Buttons whose icon couldn't be read, and when: asked again after [`ICON_RETRY`].
    icon_failed: HashMap<GroupKey, Instant>,
    pub(super) clock: ClockFace,
    /// The keyboard language of the window in front, and those set up.
    pub(super) input: Input,
    /// The screens (their ids) a window in front covers whole.
    pub(super) covered: HashSet<isize>,
    /// The pins were read, and the pins' folder's modified time then.
    pins_read: bool,
    pins_seen: Option<SystemTime>,
    rescan: Option<Task<()>>,
    /// A read of the windows is going on; another asked meanwhile waits for it (`dirty`).
    reading: bool,
    dirty: bool,
    /// Windows not on the list that were heard from, and when a read was last asked for them.
    unknown: HashMap<WindowRef, std::time::Instant>,
    follow: Vec<Task<()>>,
}

impl Tasks {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let follow = vec![
            Self::follow_windows(cx),
            Self::follow_clock(cx),
            Self::follow_cover(cx),
            Self::follow_pins(cx),
            Self::follow_status(cx),
            Self::follow_disk(cx),
            Self::follow_list(cx),
            Self::follow_input(cx),
        ];
        let mut this = Self {
            own: std::process::id(),
            pins: Vec::new(),
            windows: Vec::new(),
            groups: Vec::new(),
            order: read_order(),
            active: shell_desk::foreground(),
            recent: Vec::new(),
            status: Status::default(),
            tray: Vec::new(),
            low_disk: None,
            disk_looks: (0, 0),
            flashing: HashSet::new(),
            icons: HashMap::new(),
            icon_px: 0,
            asked: HashSet::new(),
            icon_failed: HashMap::new(),
            clock: shell_desk::clock_face(),
            input: Input::default(),
            covered: HashSet::new(),
            pins_read: false,
            pins_seen: None,
            rescan: None,
            reading: false,
            dirty: false,
            unknown: HashMap::new(),
            follow,
        };
        this.rescan_now(cx);
        this
    }

    /// The icon of a button, once read.
    pub(super) fn icon(&self, key: &GroupKey) -> Option<Arc<RenderImage>> {
        self.icons.get(key).cloned()
    }

    /// The side, in physical pixels, the icons are read at (0: not yet known).
    pub(super) const fn icon_px(&self) -> u32 {
        self.icon_px
    }

    /// A bar draws the icons `px` physical pixels wide: read at that size when it is larger than
    /// the one they are read at, all again (each shown as it was until its new one is in).
    pub(super) fn icons_at(&mut self, px: u32, cx: &mut Context<Self>) {
        if px <= self.icon_px {
            return;
        }
        self.icon_px = px;
        self.asked.clear();
        self.icon_failed.clear();
        self.read_icons(cx);
    }

    /// The windows of `group`, in the order they came.
    pub(super) fn windows_of<'a>(
        &'a self,
        group: &'a Group,
    ) -> impl Iterator<Item = &'a TaskWindow> + 'a {
        group.windows.iter().filter_map(|&ix| self.windows.get(ix))
    }

    /// A button's name: its pin's, else its program's (the file's name without `.exe`), else its
    /// first window's title.
    pub(super) fn name_of(&self, group: &Group) -> String {
        if let Some(pin) = group.pin.and_then(|ix| self.pins.get(ix)) {
            return pin.name.clone();
        }
        let first = self.windows_of(group).next();
        first
            .and_then(|w| w.program.as_ref())
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .or_else(|| first.map(|w| w.title.clone()))
            .unwrap_or_default()
    }

    /// The window on the taskbar that `window` stands for: itself, or the window at the top of
    /// its owners when only that one is listed (a dialog of a program).
    pub(super) fn button_window(&self, window: WindowRef) -> WindowRef {
        let listed = |w: WindowRef| self.windows.iter().any(|t| t.window == w);
        if listed(window) {
            return window;
        }
        shell_desk::root_owner(window)
            .filter(|&root| listed(root))
            .unwrap_or(window)
    }

    /// Whether the window in front is one of `group`'s.
    pub(super) fn is_active(&self, group: &Group) -> bool {
        self.active
            .is_some_and(|active| self.windows_of(group).any(|w| w.window == active))
    }

    /// Whether one of `group`'s windows asks for attention.
    pub(super) fn is_flashing(&self, group: &Group) -> bool {
        self.windows_of(group)
            .any(|w| self.flashing.contains(&w.window))
    }

    /// The clock now (the minute changed, or the time zone or format did).
    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        let face = shell_desk::clock_face();
        if face != self.clock {
            self.clock = face;
            cx.notify();
        }
    }

    fn follow_windows(cx: &mut Context<Self>) -> Task<()> {
        let events = shell_desk::watch_windows();
        cx.spawn(async move |this, cx| {
            while let Ok(first) = events.recv_async().await {
                let mut batch = vec![first];
                batch.extend(events.try_iter());
                if this.update(cx, |this, cx| this.heard(&batch, cx)).is_err() {
                    break;
                }
            }
        })
    }

    fn heard(&mut self, events: &[TaskEvent], cx: &mut Context<Self>) {
        let mut rescan = false;
        for event in events {
            match *event {
                TaskEvent::Created(_) | TaskEvent::Destroyed(_) | TaskEvent::MovedScreen(_) => {
                    rescan = true;
                }
                TaskEvent::Activated(window) => {
                    // The taskbar itself (a click on it): what was in front stays the window a
                    // button's click minimizes or brings forward.
                    if window.is_some_and(|w| shell_desk::process_of_window(w) == self.own) {
                        continue;
                    }
                    // A program's dialog in front (Save as, Options): its program's button is
                    // the one lit, as on Windows' taskbar.
                    let window = window.map(|w| self.button_window(w));
                    self.active = window;
                    if let Some(window) = window {
                        self.recent.retain(|&w| w != window);
                        self.recent.insert(0, window);
                        self.recent.truncate(RECENT);
                        self.flashing.remove(&window);
                        // A window shown before it was on the list (a tool window becoming an app
                        // window) is one to read.
                        rescan |= !self.windows.iter().any(|w| w.window == window);
                    }
                }
                TaskEvent::Redrawn(window) => {
                    if let Some(known) = self.windows.iter_mut().find(|w| w.window == window) {
                        known.title = shell_desk::title(window);
                        known.minimized = shell_desk::is_minimized(window);
                    } else {
                        // Made hidden and shown later without being activated (a splash before
                        // the main window, an app started in the background): read the list.
                        rescan |= self.unheard(window);
                    }
                }
                TaskEvent::Language => self.input_soon(cx),
                TaskEvent::Flashing(window) => {
                    if self.active != Some(window) {
                        self.flashing.insert(window);
                    }
                    if !self.windows.iter().any(|w| w.window == window) {
                        rescan |= self.unheard(window);
                    }
                }
            }
        }
        if rescan {
            self.rescan_soon(cx);
        }
        cx.notify();
    }

    /// The keyboard language may have changed (the shell said so, or keys that switch it came
    /// up): read at once, then a few times more as the window in front takes it (Windows switches
    /// it a moment after the keys).
    pub(super) fn input_soon(&mut self, cx: &mut Context<Self>) {
        if self.input_heard() {
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            for wait in INPUT_SETTLE {
                cx.background_executor().timer(wait).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.input_heard() {
                        cx.notify();
                    }
                }) else {
                    return;
                };
            }
        })
        .detach();
    }

    /// The keyboard language of the window in front, read now: shown when it is one of those set
    /// up (another one waits for [`Self::follow_input`], which reads them again). Whether it
    /// changed.
    fn input_heard(&mut self) -> bool {
        let now = shell_desk::input_now();
        let known = now.is_some_and(|now| self.input.languages.iter().any(|l| l.layout == now));
        if !known || self.input.languages.len() < 2 || self.input.now == now {
            return false;
        }
        log::info!("taskbar: keyboard language {now:x?} (heard)");
        self.input.now = now;
        true
    }

    fn rescan_soon(&mut self, cx: &mut Context<Self>) {
        if self.rescan.is_some() {
            return;
        }
        self.rescan = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESCAN_PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                this.rescan = None;
                this.rescan_now(cx);
            });
        }));
    }

    /// Whether a window not on the list, heard from now, is worth reading the list for: at most
    /// once in [`UNKNOWN_AGAIN`] per window (one the list leaves out on purpose, a tool window,
    /// keeps being heard from).
    fn unheard(&mut self, window: WindowRef) -> bool {
        let now = std::time::Instant::now();
        self.unknown
            .retain(|_, at| now.duration_since(*at) < UNKNOWN_AGAIN);
        if self.unknown.contains_key(&window) {
            return false;
        }
        self.unknown.insert(window, now);
        true
    }

    /// Reads the list again every [`LIST_AGAIN`], whatever was heard: a window shown in a way the
    /// shell's hook doesn't tell still gets its button.
    fn follow_list(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LIST_AGAIN).await;
                if this.update(cx, Self::rescan_now).is_err() {
                    break;
                }
            }
        })
    }

    /// Reads the list of windows again off the UI thread: the new ones in full, the others' titles
    /// only. One read at a time: one asked for during a read follows it.
    fn rescan_now(&mut self, cx: &mut Context<Self>) {
        if self.reading {
            self.dirty = true;
            return;
        }
        self.reading = true;
        let own = self.own;
        let known: HashSet<WindowRef> = self.windows.iter().map(|w| w.window).collect();
        let read = cx.background_executor().spawn(async move {
            let listed = shell_desk::listed(own);
            let fresh: Vec<TaskWindow> = listed
                .iter()
                // Bottom first: of windows found at once, the one behind came first.
                .rev()
                .filter(|w| !known.contains(w))
                .map(|&w| shell_desk::describe(w))
                .collect();
            let titles: HashMap<WindowRef, (String, bool)> = listed
                .iter()
                .filter(|w| known.contains(w))
                .map(|&w| (w, (shell_desk::title(w), shell_desk::is_minimized(w))))
                .collect();
            (titles, fresh)
        });
        cx.spawn(async move |this, cx| {
            let (titles, fresh) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.windows.retain_mut(|w| match titles.get(&w.window) {
                    Some((title, minimized)) => {
                        w.title.clone_from(title);
                        w.minimized = *minimized;
                        true
                    }
                    None => false,
                });
                for window in fresh {
                    if !this.windows.iter().any(|w| w.window == window.window) {
                        this.windows.push(window);
                    }
                }
                let alive: HashSet<WindowRef> = this.windows.iter().map(|w| w.window).collect();
                this.flashing.retain(|w| alive.contains(w));
                this.recent.retain(|w| alive.contains(w));
                this.unknown.retain(|w, _| !alive.contains(w));
                let started = std::time::Instant::now();
                this.regroup(cx);
                let took = started.elapsed();
                if took.as_millis() >= 200 {
                    log::info!("taskbar: the buttons regrouped in {} ms", took.as_millis());
                }
                this.reading = false;
                if std::mem::take(&mut this.dirty) {
                    this.rescan_now(cx);
                }
            });
        })
        .detach();
    }

    fn regroup(&mut self, cx: &mut Context<Self>) {
        self.groups = super::groups::ordered(groups(&self.pins, &self.windows, true), &self.order);
        self.read_icons(cx);
        cx.notify();
    }

    /// The button `from` dragged onto `to` (captain: the buttons couldn't be moved): it takes
    /// that place, and the order is kept for the next start. Windows' own record of its pins'
    /// order (`Taskband`, undocumented) is left as it is.
    pub(super) fn move_button(&mut self, from: &GroupKey, to: &GroupKey, cx: &mut Context<Self>) {
        use super::groups::{moved, order_key};
        let (Some(from), Some(to)) = (order_key(from), order_key(to)) else {
            return;
        };
        let shown: Vec<String> = self
            .groups
            .iter()
            .filter_map(|g| order_key(&g.key))
            .collect();
        let Some(order) = moved(&shown, &self.order, &from, &to) else {
            return;
        };
        self.order = order;
        write_order(&self.order);
        self.regroup(cx);
    }

    /// Reads the icons of buttons that have none yet, on a thread of its own at background
    /// priority (a pin's icon may come from a slow disk).
    fn read_icons(&mut self, cx: &mut Context<Self>) {
        let px = self.icon_px;
        if px == 0 {
            return;
        }
        let wanted: Vec<(GroupKey, IconSource)> = self
            .groups
            .iter()
            .filter(|g| !self.asked.contains(&g.key))
            .filter(|g| {
                self.icon_failed
                    .get(&g.key)
                    .is_none_or(|at| at.elapsed() >= ICON_RETRY)
            })
            .filter_map(|g| Some((g.key.clone(), self.icon_source(g)?)))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.asked.extend(wanted.iter().map(|(key, _)| key.clone()));
        let keys: Vec<GroupKey> = wanted.iter().map(|(key, _)| key.clone()).collect();
        let (tx, rx) = flume::bounded(1);
        crate::platform::spawn_thread("taskbar-icons", move || {
            if let Err(err) = crate::platform::sys::set_thread_background_priority() {
                log::debug!("taskbar icons: background priority refused: {err}");
            }
            let read: Vec<(GroupKey, Arc<RenderImage>)> = wanted
                .into_iter()
                .filter_map(|(key, source)| {
                    let pixels = match source {
                        IconSource::Link(link) => shell_desk::bare_icon(&link, px),
                        IconSource::App(app, program) => {
                            shell_desk::app_icon(&app, program.as_deref(), px)
                        }
                    }?;
                    Some((key, crate::media::to_render_image(pixels)?))
                })
                .collect();
            let _ = tx.send(read);
        });
        cx.spawn(async move |this, cx| {
            let Ok(read) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // Read at a size since given up: the read at the new one has them all.
                if px != this.icon_px {
                    return;
                }
                // The ones not read (a slow or unplugged disk, a program being installed) are
                // asked for again later.
                for key in keys {
                    if read.iter().any(|(k, _)| *k == key) {
                        this.icon_failed.remove(&key);
                    } else {
                        this.asked.remove(&key);
                        this.icon_failed.insert(key, Instant::now());
                    }
                }
                this.icons.extend(read);
                cx.notify();
            });
        })
        .detach();
    }

    fn icon_source(&self, group: &Group) -> Option<IconSource> {
        if let Some(pin) = group.pin.and_then(|ix| self.pins.get(ix)) {
            return Some(IconSource::Link(pin.link.clone()));
        }
        let first = self.windows_of(group).next()?;
        Some(IconSource::App(first.app.clone()?, first.program.clone()))
    }

    fn follow_clock(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(wait) = this.update(cx, |this, cx| {
                    this.tick(cx);
                    this.clock.next_minute
                }) else {
                    break;
                };
                cx.background_executor()
                    .timer(Duration::from_secs(wait))
                    .await;
            }
        })
    }

    /// Checks the window in front for covering its screen, every [`COVER_CHECK`]. The taskbar
    /// process's own (the overview of the windows) never does.
    fn follow_cover(cx: &mut Context<Self>) -> Task<()> {
        let own = std::process::id();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(COVER_CHECK).await;
                let covered: HashSet<isize> = shell_desk::foreground()
                    .filter(|&w| shell_desk::process_of_window(w) != own)
                    .filter(|&w| shell_desk::covers_its_screen(w))
                    .and_then(shell_desk::screen_of_window)
                    .map(|screen| screen.id)
                    .into_iter()
                    .collect();
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.covered != covered {
                        this.covered = covered;
                        cx.notify();
                    }
                }) else {
                    break;
                };
            }
        })
    }

    /// Reads the pins at the start, and again when their folder changed.
    fn follow_pins(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((read_before, seen)) =
                    this.update(cx, |this, _| (this.pins_read, this.pins_seen))
                else {
                    break;
                };
                let read = cx
                    .background_executor()
                    .spawn(async move {
                        let now = shell_desk::pins_stamp();
                        (!read_before || now != seen).then(|| (now, shell_desk::pins()))
                    })
                    .await;
                if let Some((now, pins)) = read {
                    let Ok(()) = this.update(cx, |this, cx| this.take_pins(now, pins, cx)) else {
                        break;
                    };
                }
                cx.background_executor().timer(PINS_CHECK).await;
            }
        })
    }

    /// The pins as read when their folder changed last at `now`.
    fn take_pins(&mut self, now: Option<SystemTime>, pins: Vec<Pin>, cx: &mut Context<Self>) {
        self.pins_read = true;
        self.pins_seen = now;
        if self.pins != pins {
            // A pin's icon is its shortcut's: read again for the pins that changed, the others
            // keep theirs (no flicker of every pin for one pinned or unpinned).
            let kept: HashSet<PathBuf> = pins
                .iter()
                .filter(|pin| self.pins.contains(pin))
                .map(|pin| pin.link.clone())
                .collect();
            let stays = |key: &GroupKey| match key {
                GroupKey::Pin(link) => kept.contains(link),
                _ => true,
            };
            self.asked.retain(|key| stays(key));
            self.icons.retain(|key, _| stays(key));
            self.pins = pins;
            self.regroup(cx);
        }
    }

    /// Pins the shortcuts and programs dropped on the bar (`paths`), and shows the pins as they are
    /// then at once.
    pub(super) fn pin_files(paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    for path in &paths {
                        match shell_desk::pin_file(path) {
                            Ok(pin) => log::info!("taskbar: pinned {}", pin.display()),
                            Err(err) => log::warn!("taskbar: {} not pinned: {err}", path.display()),
                        }
                    }
                    (shell_desk::pins_stamp(), shell_desk::pins())
                })
                .await;
            let _ = this.update(cx, |this, cx| this.take_pins(read.0, read.1, cx));
        })
        .detach();
    }

    /// Pins the button `key`'s app, or takes its pin away, and shows the pins as they are then at
    /// once (without waiting for the next look at their folder).
    pub(super) fn toggle_pin(&mut self, key: &GroupKey, cx: &mut Context<Self>) {
        let Some(group) = self.groups.iter().find(|g| &g.key == key) else {
            return;
        };
        let change = if let Some(pin) = group.pin.and_then(|ix| self.pins.get(ix)) {
            PinChange::Unpin(pin.link.clone())
        } else {
            let Some(first) = self.windows_of(group).next() else {
                return;
            };
            let model_id = match &first.app {
                Some(AppId::Model(id)) => Some(id.clone()),
                _ => None,
            };
            PinChange::Pin {
                name: self.name_of(group),
                program: first.program.clone(),
                model_id,
            }
        };
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    let done = match change {
                        PinChange::Pin {
                            name,
                            program,
                            model_id,
                        } => shell_desk::pin(&name, program.as_deref(), model_id.as_deref())
                            .map(drop),
                        PinChange::Unpin(link) => shell_desk::unpin(&link),
                    };
                    if let Err(err) = done {
                        log::warn!("taskbar: the pin didn't change: {err}");
                    }
                    (shell_desk::pins_stamp(), shell_desk::pins())
                })
                .await;
            let _ = this.update(cx, |this, cx| this.take_pins(read.0, read.1, cx));
        })
        .detach();
    }
}

/// A pin to add or take away ([`Tasks::toggle_pin`]).
enum PinChange {
    /// Pin an app by its program and AppUserModelID.
    Pin {
        name: String,
        program: Option<PathBuf>,
        model_id: Option<String>,
    },
    /// Take the pin with this shortcut away.
    Unpin(PathBuf),
}

impl Tasks {
    /// Looks at the system drive's free room every [`DISK_CHECK`], off the UI thread.
    fn follow_disk(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(look) = this.update(cx, |this, _| this.next_disk_look()) else {
                    break;
                };
                let low = cx.background_executor().spawn(async { low_disk() }).await;
                let Ok(()) = this.update(cx, |this, cx| this.set_low_disk(look, low, cx)) else {
                    break;
                };
                cx.background_executor().timer(DISK_CHECK).await;
            }
        })
    }

    /// Looks at the system drive's free room now (the Recycle Bin was just emptied).
    pub(super) fn look_at_disk(&mut self, cx: &mut Context<Self>) {
        let look = self.next_disk_look();
        let low = cx.background_executor().spawn(async { low_disk() });
        cx.spawn(async move |this, cx| {
            let low = low.await;
            let _ = this.update(cx, |this, cx| this.set_low_disk(look, low, cx));
        })
        .detach();
    }

    const fn next_disk_look(&mut self) -> u64 {
        self.disk_looks.0 += 1;
        self.disk_looks.0
    }

    fn set_low_disk(
        &mut self,
        look: u64,
        low: Option<(PathBuf, u64, u64)>,
        cx: &mut Context<Self>,
    ) {
        if look < self.disk_looks.1 {
            return;
        }
        self.disk_looks.1 = look;
        if self.low_disk != low {
            self.low_disk = low;
            cx.notify();
        }
    }

    /// Reads the keyboard language of the window in front every [`INPUT_CHECK`], and the languages
    /// set up now and then.
    fn follow_input(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut checks = 0u32;
            let mut seen = None;
            loop {
                let now = shell_desk::input_now();
                let Ok(()) = this.update(cx, |this, cx| {
                    // A layout not among those read: read them again, once for it.
                    let new = now != seen
                        && now.is_some_and(|now| {
                            !this.input.languages.iter().any(|l| l.layout == now)
                        });
                    seen = now;
                    let languages = if checks == 0 || new {
                        checks = LANGUAGES_AGAIN;
                        Some(shell_desk::input_languages())
                    } else {
                        None
                    };
                    checks -= 1;
                    let mut input = Input {
                        now,
                        languages: languages.unwrap_or_else(|| this.input.languages.clone()),
                    };
                    if input.languages.len() < 2 {
                        input.now = None;
                    }
                    if this.input != input {
                        if this.input.now != input.now {
                            log::info!("taskbar: keyboard language {:x?} (looked)", input.now);
                        }
                        this.input = input;
                        cx.notify();
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(INPUT_CHECK).await;
            }
        })
    }

    /// Reads the network's reach and the sound every [`STATUS_CHECK`], off the UI thread.
    fn follow_status(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let status = cx
                    .background_executor()
                    .spawn(async { shell_desk::status() })
                    .await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.status != status {
                        this.status = status;
                        cx.notify();
                    }
                    this.follow_tone(cx);
                }) else {
                    break;
                };
                cx.background_executor().timer(STATUS_CHECK).await;
            }
        })
    }
}

/// The keyboard language of the window in front and the languages set up. The taskbar shows it
/// with two or more set up, as Windows' does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Input {
    /// The layout of the window in front (`None` with fewer than two languages).
    pub(super) now: Option<isize>,
    pub(super) languages: Vec<InputLanguage>,
}

impl Input {
    /// The language the window in front types in: its layout, else one of the same language (a
    /// layout loaded by a program only).
    pub(super) fn current(&self) -> Option<&InputLanguage> {
        let now = self.now?;
        self.languages.iter().find(|l| l.layout == now).or_else(|| {
            self.languages
                .iter()
                .find(|l| l.layout & 0xFFFF == now & 0xFFFF)
        })
    }
}

/// An icon of the notification area, and its picture.
pub(super) struct TrayEntry {
    pub(super) icon: TrayIcon,
    pub(super) image: Option<Arc<RenderImage>>,
    /// The picture was made for a dark bar.
    dark: bool,
}

/// A single-toned icon made for a bar of the other tone (Windows 10's own white icons, Safely
/// Remove Hardware's, on a light bar) all but disappears: drawn with its lightness turned over,
/// its shading kept. Icons with colours, and those that show already, stay as they are.
fn legible(mut icon: Thumbnail, dark_bar: bool) -> Thumbnail {
    let pixels = icon.rgba.as_chunks::<4>().0;
    let toneless = |p: &[u8; 4]| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) <= 40;
    let lightness =
        |p: &[u8; 4]| (u32::from(p[0]) * 54 + u32::from(p[1]) * 183 + u32::from(p[2]) * 19) >> 8;
    let seen: Vec<&[u8; 4]> = pixels.iter().filter(|p| p[3] >= 64).collect();
    if seen.is_empty() || seen.iter().filter(|p| toneless(p)).count() * 10 < seen.len() * 9 {
        return icon;
    }
    let mean =
        seen.iter().map(|p| lightness(p)).sum::<u32>() / u32::try_from(seen.len()).unwrap_or(1);
    let clashes = if dark_bar { mean < 80 } else { mean > 175 };
    if !clashes {
        return icon;
    }
    for p in icon.rgba.as_chunks_mut::<4>().0 {
        if toneless(p) {
            let turned = u8::try_from(255 - lightness(p).min(255)).unwrap_or(0);
            p[0] = turned;
            p[1] = turned;
            p[2] = turned;
        }
    }
    icon
}

impl Tasks {
    /// Follows the notification area's icons (`platform::desk::host_tray`).
    pub(super) fn follow_tray(
        &mut self,
        icons: flume::Receiver<Vec<TrayIcon>>,
        cx: &mut Context<Self>,
    ) {
        self.follow.push(cx.spawn(async move |this, cx| {
            while let Ok(first) = icons.recv_async().await {
                // A burst of changes: only the last counts.
                let latest = icons.try_iter().last().unwrap_or(first);
                if this
                    .update(cx, |this, cx| this.take_tray(latest, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// Takes the icons now; a picture that didn't change is kept as it was drawn (for the same
    /// light or dark bar: [`legible`]).
    fn take_tray(&mut self, icons: Vec<TrayIcon>, cx: &mut Context<Self>) {
        let dark = crate::theme::is_dark();
        let mut before: HashMap<TrayIconId, TrayEntry> = self
            .tray
            .drain(..)
            .map(|entry| (entry.icon.id, entry))
            .collect();
        self.tray = icons
            .into_iter()
            .map(|icon| {
                let image = match before.remove(&icon.id) {
                    Some(old) if old.icon.pixels == icon.pixels && old.dark == dark => old.image,
                    _ => icon
                        .pixels
                        .clone()
                        .map(|pixels| legible(pixels, dark))
                        .and_then(crate::media::to_render_image),
                };
                TrayEntry { icon, image, dark }
            })
            .collect();
        cx.notify();
    }

    /// The icons drawn again when the bar turned light or dark (their tone follows it).
    fn follow_tone(&mut self, cx: &mut Context<Self>) {
        if self
            .tray
            .first()
            .is_some_and(|e| e.dark != crate::theme::is_dark())
        {
            let icons = self.tray.iter().map(|e| e.icon.clone()).collect();
            self.take_tray(icons, cx);
        }
    }
}

/// Where a button's icon comes from.
enum IconSource {
    /// A pin's shortcut, drawn without its arrow.
    Link(PathBuf),
    /// An app, and its program's file.
    App(crate::platform::desk::AppId, Option<PathBuf>),
}

/// Whether a drive with `free` of `total` bytes free is short of room.
fn is_low(free: u64, total: u64) -> bool {
    total > 0 && (free < LOW_BYTES || free.saturating_mul(100) < total.saturating_mul(LOW_PERCENT))
}

/// The system drive, with its free and total bytes, when it is short of room. Reads the drive:
/// background thread.
fn low_disk() -> Option<(PathBuf, u64, u64)> {
    let root = PathBuf::from(format!(
        "{}\\",
        std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
    ));
    let shell: &dyn crate::shell::Shell = &crate::platform::SystemShell;
    shell
        .disk_spaces(std::slice::from_ref(&root))
        .into_iter()
        .next()
        .and_then(|(root, (free, total))| is_low(free, total).then_some((root, free, total)))
}

/// Where the buttons' order is kept: `%LOCALAPPDATA%\Prostor\taskbar-order.txt`, a key a line.
fn order_file() -> Option<std::path::PathBuf> {
    crate::platform::paths::local_dir().map(|dir| dir.join("taskbar-order.txt"))
}

fn read_order() -> Vec<String> {
    let text = order_file()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn write_order(order: &[String]) {
    let Some(file) = order_file() else {
        return;
    };
    let mut text = order.join("\n");
    text.push('\n');
    if let Err(err) = std::fs::write(&file, text) {
        log::warn!("taskbar: the buttons' order wasn't kept: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::{Thumbnail, is_low, legible};

    fn icon(rgba: [u8; 4]) -> Thumbnail {
        Thumbnail {
            width: 2,
            height: 1,
            rgba: [rgba, [0, 0, 0, 0]].concat(),
        }
    }

    #[test]
    fn a_white_icon_turns_dark_on_a_light_bar_and_back() {
        let white = icon([250, 250, 250, 255]);
        let on_light = legible(white.clone(), false);
        assert!(on_light.rgba[0] < 20, "dark now: {:?}", &on_light.rgba[..4]);
        assert_eq!(on_light.rgba[3], 255, "its shape kept");
        assert_eq!(legible(white.clone(), true), white, "fine on a dark bar");
        let black = icon([10, 10, 10, 255]);
        assert!(legible(black, true).rgba[0] > 230);
        // Colours stay, whatever the bar.
        let red = icon([220, 30, 30, 255]);
        assert_eq!(legible(red.clone(), false), red);
    }

    #[test]
    fn a_drive_is_short_of_room_under_ten_gigabytes_or_ten_percent() {
        const GB: u64 = 1024 * 1024 * 1024;
        assert!(is_low(8 * GB, 500 * GB));
        assert!(is_low(40 * GB, 1000 * GB));
        assert!(!is_low(14 * GB, 120 * GB));
        assert!(!is_low(0, 0));
    }
}
