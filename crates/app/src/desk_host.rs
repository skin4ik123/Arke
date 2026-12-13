//! The resident Arke keeps Arke's own desktop and taskbar running (`arke.exe --desk desktop
//! taskbar`, `desk.rs`) while Settings › Integration › "Arke's desktop" or "Arke's taskbar" is on:
//! it starts the process with the parts that are on, starts it again when it ends on its own
//! (after a pause that grows while it keeps ending soon after starting), starts it anew when the
//! parts change, and ends it when both go off. Quitting Prostor ends it first and then puts
//! Windows' taskbar back (`give_taskbar_back`); when Prostor ends any other way (a crash, Task
//! Manager) the desktop's process sees it, puts the taskbar back itself and ends (`desk.rs`).
//! Windows' own desktop shows again whenever the desktop's process is gone.
//!
//! The desktop runs in a process of its own rather than as a window of the resident one: the
//! resident Arke goes by whether it has windows open (background priority, quiet updates,
//! quitting), and a desktop that stops can't take the file windows with it.

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, Entity};
use parking_lot::Mutex;

use crate::desk::Parts;
use crate::settings::SettingsStore;

/// A desktop that ran at least this long ended for a reason of its own: it is started again at
/// once, and the pauses start over.
const STEADY: Duration = Duration::from_secs(300);

/// How long the host waits between looks at the desktop's process.
const LOOK: Duration = Duration::from_secs(1);

/// The pause before the desktop is started again after it ended `ended` times in a row soon after
/// starting.
fn pause_after(ended: u32) -> Duration {
    match ended {
        0 | 1 => Duration::from_secs(2),
        2 => Duration::from_secs(10),
        _ => Duration::from_secs(60),
    }
}

/// Follows the settings in the resident Arke: the desktop's process runs while a part is on.
pub(crate) fn follow(store: &Entity<SettingsStore>, cx: &mut App) {
    let (tx, rx) = flume::unbounded::<Parts>();
    let running: Running = Arc::default();
    let host = Arc::clone(&running);
    crate::platform::spawn_thread("desk-host", move || run(&rx, &host));
    // Prostor quitting (its tray's Quit, an update, the uninstaller): the desktop's process ends
    // first, then Windows' taskbar comes back, before this process is gone.
    cx.on_app_quit(move |_| {
        end(&running);
        async {}
    })
    .detach();
    // The parts the settings want, once they are read (before that their values are defaults:
    // nothing is started or ended then).
    let wanted = |store: &SettingsStore| {
        store.loaded.then_some(Parts {
            desktop: store.settings.own_desktop,
            taskbar: store.settings.own_taskbar,
        })
    };
    // Read already (a start with the settings file there): no change will tell, so now.
    let mut sent: Option<Parts> = wanted(store.read(cx));
    if let Some(parts) = sent {
        let _ = tx.send(parts);
    }
    cx.observe(store, move |store, cx| {
        let Some(parts) = wanted(store.read(cx)) else {
            return;
        };
        if sent != Some(parts) {
            sent = Some(parts);
            let _ = tx.send(parts);
        }
    })
    .detach();
}

/// `arke.exe --restore-taskbar`: puts Windows' taskbar back as it was before Arke's hid it, with
/// nothing else started (for a shortcut kept against the unexpected, and the fork's checks).
pub(crate) const RESTORE_TASKBAR_ARG: &str = "--restore-taskbar";

/// Runs [`RESTORE_TASKBAR_ARG`].
pub(crate) fn restore_taskbar() -> std::process::ExitCode {
    give_taskbar_back();
    std::process::ExitCode::SUCCESS
}

/// Puts Windows' taskbar back if Arke's hid it and its process is gone (`platform::desk::bar`):
/// the strips Arke's taskbars kept are given back first, whether their process ended well or not,
/// then Windows' taskbar gets its own strip and its state again, and the desktop's icons the work
/// area's change moved go back where they were right before.
pub(crate) fn give_taskbar_back() {
    give_taskbar_back_then(false);
}

/// [`give_taskbar_back`] at the start of Prostor: the icons go back on a thread of their own, so
/// the desktop and the taskbar start at once (after a shutdown, Windows had laid them all out
/// again, and putting them back takes a few seconds).
fn give_taskbar_back_at_start() {
    give_taskbar_back_then(true);
}

fn give_taskbar_back_then(icons_aside: bool) {
    use crate::platform::desk::{
        native_taskbar_state, remove_strips, restore_native, taskbar_strips,
    };
    let strips = taskbar_strips().and_then(|file| {
        let text = std::fs::read_to_string(&file).ok()?;
        let _ = std::fs::remove_file(&file);
        Some(text)
    });
    let state = native_taskbar_state().filter(|file| file.exists());
    // Nothing to give back (Prostor quit well last time): the icons aren't read either, which
    // takes a moment the start would wait for.
    if strips.is_none() && state.is_none() {
        return;
    }
    // Where the desktop's icons are before the work area changes, to put back any it moves. A
    // taskbar that didn't give its strip back (ended by Task Manager, a crash) left a desktop the
    // shell laid out again: where Prostor's desktop last saw them, then.
    let before = if strips.is_some() {
        crate::desk::items_as_last_seen()
    } else {
        crate::desk::items_now()
    };
    if let Some(text) = &strips {
        let windows: Vec<isize> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
        remove_strips(&windows);
    }
    let restored = state.is_some_and(|state| restore_native(&state));
    if (strips.is_some() || restored)
        && let Some(before) = before
    {
        if icons_aside {
            crate::platform::spawn_thread("desk-icons-back-start", move || {
                crate::desk::put_items_back(&before, std::time::Duration::ZERO);
            });
        } else {
            crate::desk::put_items_back(&before, std::time::Duration::ZERO);
        }
    }
}

/// The desktop's process, shared between the host's thread and the quit handler.
type Running = Arc<Mutex<Slot>>;

#[derive(Default)]
struct Slot {
    /// The running process and when it started.
    child: Option<(Child, Instant)>,
    /// Prostor is quitting: no process starts again.
    quitting: bool,
}

/// Ends the desktop's process for good, if it runs, and gives Windows' taskbar back.
fn end(running: &Running) {
    let child = {
        let mut slot = running.lock();
        slot.quitting = true;
        slot.child.take()
    };
    if let Some((mut process, _)) = child {
        let _ = process.kill();
        let _ = process.wait();
    }
    give_taskbar_back();
}

/// Kills the desktop's process in `slot`, if any; true when one ran.
fn kill(slot: &mut Slot) -> bool {
    let Some((mut process, _)) = slot.child.take() else {
        return false;
    };
    let _ = process.kill();
    let _ = process.wait();
    true
}

/// After this many ends in a row soon after starting, the desktop isn't started again until its
/// parts change (or Prostor starts again): Windows' own desktop and taskbar stay meanwhile,
/// rather than coming and going every minute.
const GIVE_UP_AFTER: u32 = 6;

/// One look at the desktop's process, unless Prostor is quitting: ends it when the parts went
/// off or changed, notes when it ended on its own, and starts it when a part is on. Runs under
/// the slot's lock, so Windows' taskbar is given back by the caller, after it (`Look::give_back`).
fn tend(slot: &mut Slot, parts: Parts, running: &mut Parts, ended: &mut u32) -> Look {
    let mut look = Look {
        next: Next::Look,
        give_back: false,
    };
    if slot.quitting {
        look.next = Next::Stop;
        return look;
    }
    let want = parts.any();
    // Other parts, or none: the process ends, and starts again with the other parts on the next
    // look, once Windows' taskbar was given back (giving it back after the new one started would
    // undo what the new one did).
    if (!want || *running != parts) && kill(slot) {
        look.give_back = true;
        *ended = 0;
        return look;
    }
    if *running != parts && slot.child.is_none() {
        // New parts start over, also after giving up.
        *ended = 0;
        *running = parts;
    }
    if let Some((process, started)) = slot.child.as_mut()
        && let Ok(Some(status)) = process.try_wait()
    {
        *ended = if started.elapsed() >= STEADY {
            0
        } else {
            *ended + 1
        };
        slot.child = None;
        look.give_back = true;
        if want {
            log::warn!("desktop: its process ended ({status})");
            gave_up(*ended);
            look.next = Next::Pause(pause_after(*ended));
            return look;
        }
    }
    if want && slot.child.is_none() && *ended < GIVE_UP_AFTER {
        match start(parts) {
            Ok(process) => {
                slot.child = Some((process, Instant::now()));
                *running = parts;
            }
            Err(err) => {
                log::warn!("desktop: not started: {err}");
                *ended += 1;
                gave_up(*ended);
                look.next = Next::Pause(pause_after(*ended));
            }
        }
    }
    look
}

/// Says so when `ended` ends in a row mean the desktop isn't started again.
fn gave_up(ended: u32) {
    if ended == GIVE_UP_AFTER {
        log::error!("desktop: it kept ending; Windows' own stays until its parts change");
    }
}

/// What a look at the desktop's process asks of the host's thread once the lock is let go.
struct Look {
    next: Next,
    /// The process ended: Windows' taskbar comes back (which can take a couple of seconds, so
    /// not while the quit handler could be waiting for the lock).
    give_back: bool,
}

/// What the host's thread does after a look at the desktop's process.
enum Next {
    /// Looks again after a while.
    Look,
    /// Waits this long first: the process ended on its own.
    Pause(Duration),
    /// Prostor is quitting: the thread ends.
    Stop,
}

/// The host's thread: keeps the desktop's process as `wanted` says until the channel closes or
/// Prostor quits.
fn run(wanted: &flume::Receiver<Parts>, shared: &Running) {
    // A desktop that ended with an earlier Prostor may have left Windows' taskbar hidden.
    let started = Instant::now();
    give_taskbar_back_at_start();
    log::info!(
        "desktop host: ready to start the desktop after {} ms",
        started.elapsed().as_millis()
    );
    let mut parts = Parts::default();
    // The parts the running process draws.
    let mut running = Parts::default();
    let mut ended = 0u32;
    loop {
        match wanted.recv_timeout(LOOK) {
            Ok(p) => parts = p,
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => break,
        }
        let look = tend(&mut shared.lock(), parts, &mut running, &mut ended);
        if look.give_back {
            give_taskbar_back();
        }
        match look.next {
            Next::Look => {}
            // Woken early by a change of the parts.
            Next::Pause(pause) => {
                if let Ok(p) = wanted.recv_timeout(pause) {
                    parts = p;
                }
            }
            Next::Stop => return,
        }
    }
    let killed = kill(&mut shared.lock());
    if killed {
        give_taskbar_back();
    }
}

/// Starts this exe as the desktop's process drawing `parts`. It ends itself when this process
/// ends, after it put Windows' taskbar back: a job that ended it with this one would leave the
/// taskbar hidden after a crash.
fn start(parts: Parts) -> std::io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(crate::desk::ARG)
        .args(parts.words())
        .arg(crate::desk::host_word(std::process::id()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_go_by_name_and_the_bare_flag_is_the_desktop() {
        let both = Parts {
            desktop: true,
            taskbar: true,
        };
        assert_eq!(both.words(), ["desktop", "taskbar"]);
        let words: Vec<String> = both.words().into_iter().map(String::from).collect();
        assert_eq!(Parts::from_words(&words), both);
        assert_eq!(
            Parts::from_words(&[]),
            Parts {
                desktop: true,
                taskbar: false
            }
        );
        assert_eq!(
            Parts::from_words(&["taskbar".into()]),
            Parts {
                desktop: false,
                taskbar: true
            }
        );
        assert!(!Parts::default().any());
        // The host's word names no part.
        let hosted: Vec<String> = vec!["taskbar".into(), crate::desk::host_word(42)];
        assert_eq!(
            Parts::from_words(&hosted),
            Parts {
                desktop: false,
                taskbar: true
            }
        );
        assert_eq!(crate::desk::host_of(&hosted), Some(42));
        assert_eq!(crate::desk::host_of(&["taskbar".into()]), None);
        assert_eq!(
            Parts::from_words(&[crate::desk::host_word(42)]),
            Parts {
                desktop: true,
                taskbar: false
            }
        );
    }

    #[test]
    fn a_desktop_that_keeps_ending_is_given_up_until_its_parts_change() {
        let parts = Parts {
            desktop: true,
            taskbar: false,
        };
        let mut slot = Slot::default();
        let mut running = parts;
        let mut ended = GIVE_UP_AFTER;
        let look = tend(&mut slot, parts, &mut running, &mut ended);
        assert!(slot.child.is_none(), "not started again");
        assert!(matches!(look.next, Next::Look));
        assert!(!look.give_back);
        assert_eq!(ended, GIVE_UP_AFTER);
    }

    #[test]
    fn a_desktop_ending_again_and_again_waits_longer() {
        assert_eq!(pause_after(1), Duration::from_secs(2));
        assert_eq!(pause_after(2), Duration::from_secs(10));
        assert_eq!(pause_after(5), Duration::from_secs(60));
    }
}
