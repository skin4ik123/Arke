//! What every taskbar shows, kept in one place for all screens: the windows (heard through the
//! shell's hook, read again only for what changed), the pins, the window in front, the windows
//! asking for attention, the apps' icons, the clock, and the screens a window covers whole.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui::{Context, RenderImage, Task};

use super::groups::{Group, GroupKey, groups};
use crate::platform::desk::{
    self as shell_desk, AppId, ClockFace, Pin, Status, TaskEvent, TaskWindow, TrayIcon, TrayIconId,
};
use crate::platform::types::WindowRef;

/// The icons' side as read, in physical pixels: sharp up to twice the 24 pixels they are drawn.
const ICON_PX: u32 = 48;

/// How long windows coming and going are gathered before the list is read again.
const RESCAN_PAUSE: Duration = Duration::from_millis(80);

/// How often the window in front is checked for covering its screen (a film going full screen
/// fires no event of the shell's).
const COVER_CHECK: Duration = Duration::from_millis(500);

/// How often the pins' folder is looked at for pins Windows added or took away.
const PINS_CHECK: Duration = Duration::from_secs(10);

/// How often the network's reach and the sound are read for the quick settings button.
const STATUS_CHECK: Duration = Duration::from_secs(2);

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
    /// Windows asking for attention, until they come to the front.
    pub(super) flashing: HashSet<WindowRef>,
    icons: HashMap<GroupKey, Arc<RenderImage>>,
    asked: HashSet<GroupKey>,
    pub(super) clock: ClockFace,
    /// The screens (their ids) a window in front covers whole.
    pub(super) covered: HashSet<isize>,
    /// The pins were read, and the pins' folder's modified time then.
    pins_read: bool,
    pins_seen: Option<SystemTime>,
    rescan: Option<Task<()>>,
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
        ];
        let mut this = Self {
            own: std::process::id(),
            pins: Vec::new(),
            windows: Vec::new(),
            groups: Vec::new(),
            active: shell_desk::foreground(),
            recent: Vec::new(),
            status: Status::default(),
            tray: Vec::new(),
            low_disk: None,
            flashing: HashSet::new(),
            icons: HashMap::new(),
            asked: HashSet::new(),
            clock: shell_desk::clock_face(),
            covered: HashSet::new(),
            pins_read: false,
            pins_seen: None,
            rescan: None,
            follow,
        };
        this.rescan_now(cx);
        this
    }

    /// The icon of a button, once read.
    pub(super) fn icon(&self, key: &GroupKey) -> Option<Arc<RenderImage>> {
        self.icons.get(key).cloned()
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
                    }
                }
                TaskEvent::Flashing(window) => {
                    if self.active != Some(window) {
                        self.flashing.insert(window);
                    }
                }
            }
        }
        if rescan {
            self.rescan_soon(cx);
        }
        cx.notify();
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

    /// Reads the list of windows again off the UI thread: the new ones in full, the others' titles
    /// only.
    fn rescan_now(&mut self, cx: &mut Context<Self>) {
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
                this.windows.extend(fresh);
                let alive: HashSet<WindowRef> = this.windows.iter().map(|w| w.window).collect();
                this.flashing.retain(|w| alive.contains(w));
                this.recent.retain(|w| alive.contains(w));
                this.regroup(cx);
            });
        })
        .detach();
    }

    fn regroup(&mut self, cx: &mut Context<Self>) {
        let ours = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .opens_file_explorer();
        self.groups = groups(&self.pins, &self.windows, ours);
        self.read_icons(cx);
        cx.notify();
    }

    /// Reads the icons of buttons that have none yet, on a thread of its own at background
    /// priority (a pin's icon may come from a slow disk).
    fn read_icons(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<(GroupKey, IconSource)> = self
            .groups
            .iter()
            .filter(|g| !self.asked.contains(&g.key))
            .filter_map(|g| Some((g.key.clone(), self.icon_source(g)?)))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.asked.extend(wanted.iter().map(|(key, _)| key.clone()));
        let (tx, rx) = flume::bounded(1);
        crate::platform::spawn_thread("taskbar-icons", move || {
            if let Err(err) = crate::platform::sys::set_thread_background_priority() {
                log::debug!("taskbar icons: background priority refused: {err}");
            }
            let read: Vec<(GroupKey, Arc<RenderImage>)> = wanted
                .into_iter()
                .filter_map(|(key, source)| {
                    let pixels = match source {
                        IconSource::Link(link) => shell_desk::bare_icon(&link, ICON_PX),
                        IconSource::App(app, program) => {
                            shell_desk::app_icon(&app, program.as_deref(), ICON_PX)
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

    /// Checks the window in front for covering its screen, every [`COVER_CHECK`].
    fn follow_cover(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(COVER_CHECK).await;
                let covered: HashSet<isize> = shell_desk::foreground()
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
            self.pins = pins;
            // A pin's icon is its shortcut's: read again with the new pins.
            self.asked.retain(|key| !matches!(key, GroupKey::Pin(_)));
            self.icons.retain(|key, _| !matches!(key, GroupKey::Pin(_)));
            self.regroup(cx);
        }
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
                let low = cx
                    .background_executor()
                    .spawn(async {
                        let root = PathBuf::from(format!(
                            "{}\\",
                            std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
                        ));
                        let shell: &dyn crate::shell::Shell = &crate::platform::SystemShell;
                        shell
                            .disk_spaces(std::slice::from_ref(&root))
                            .into_iter()
                            .next()
                            .and_then(|(root, (free, total))| {
                                is_low(free, total).then_some((root, free, total))
                            })
                    })
                    .await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.low_disk != low {
                        this.low_disk = low;
                        cx.notify();
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(DISK_CHECK).await;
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
                }) else {
                    break;
                };
                cx.background_executor().timer(STATUS_CHECK).await;
            }
        })
    }
}

/// An icon of the notification area, and its picture.
pub(super) struct TrayEntry {
    pub(super) icon: TrayIcon,
    pub(super) image: Option<Arc<RenderImage>>,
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

    /// Takes the icons now; a picture that didn't change is kept as it was drawn.
    fn take_tray(&mut self, icons: Vec<TrayIcon>, cx: &mut Context<Self>) {
        let mut before: HashMap<TrayIconId, TrayEntry> = self
            .tray
            .drain(..)
            .map(|entry| (entry.icon.id, entry))
            .collect();
        self.tray = icons
            .into_iter()
            .map(|icon| {
                let image = match before.remove(&icon.id) {
                    Some(old) if old.icon.pixels == icon.pixels => old.image,
                    _ => icon.pixels.clone().and_then(crate::media::to_render_image),
                };
                TrayEntry { icon, image }
            })
            .collect();
        cx.notify();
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

#[cfg(test)]
mod tests {
    use super::is_low;

    #[test]
    fn a_drive_is_short_of_room_under_ten_gigabytes_or_ten_percent() {
        const GB: u64 = 1024 * 1024 * 1024;
        assert!(is_low(8 * GB, 500 * GB));
        assert!(is_low(40 * GB, 1000 * GB));
        assert!(!is_low(14 * GB, 120 * GB));
        assert!(!is_low(0, 0));
    }
}
