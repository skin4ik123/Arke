//! The resident Arke keeps Arke's own desktop running (`arke.exe --desk`, `desk.rs`) while
//! Settings › Integration › "Arke's desktop" is on: it starts it, starts it again when it ends on
//! its own (after a pause that grows while it keeps ending soon after starting), and ends it when
//! the setting goes off. A job ends it with Arke however Arke ends, and Windows' own desktop shows
//! again then, as it does whenever the desktop's process is gone.
//!
//! The desktop runs in a process of its own rather than as a window of the resident one: the
//! resident Arke goes by whether it has windows open (background priority, quiet updates,
//! quitting), and a desktop that stops can't take the file windows with it.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use gpui::{App, Entity};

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

/// Follows the setting in the resident Arke: the desktop's process runs while it is on.
pub(crate) fn follow(store: &Entity<SettingsStore>, cx: &mut App) {
    let (tx, rx) = flume::unbounded::<bool>();
    crate::platform::spawn_thread("desk-host", move || run(&rx));
    let mut sent: Option<bool> = None;
    cx.observe(store, move |store, cx| {
        let store = store.read(cx);
        // Before the settings load their values are defaults: nothing is started or ended then.
        if !store.loaded {
            return;
        }
        let wanted = store.settings.own_desktop;
        if sent != Some(wanted) {
            sent = Some(wanted);
            let _ = tx.send(wanted);
        }
    })
    .detach();
}

/// Puts Windows' taskbar back if Arke's hid it and its process is gone (`platform::desk::bar`).
fn give_taskbar_back() {
    if let Some(state) = crate::platform::desk::native_taskbar_state() {
        crate::platform::desk::restore_native(&state);
    }
}

/// The host's thread: keeps the desktop's process as `wanted` says until the channel closes.
fn run(wanted: &flume::Receiver<bool>) {
    // A desktop that ended with the Arke before this one may have left Windows' taskbar hidden.
    give_taskbar_back();
    let mut want = false;
    let mut child: Option<(Child, Instant)> = None;
    let mut ended = 0u32;
    loop {
        match wanted.recv_timeout(LOOK) {
            Ok(w) => want = w,
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => break,
        }
        if let Some((process, started)) = child.as_mut()
            && let Ok(Some(status)) = process.try_wait()
        {
            ended = if started.elapsed() >= STEADY {
                0
            } else {
                ended + 1
            };
            child = None;
            give_taskbar_back();
            if want {
                log::warn!("desktop: its process ended ({status}); starting it again");
                std::thread::sleep(pause_after(ended));
            }
        }
        if want && child.is_none() {
            match start() {
                Ok(process) => child = Some((process, Instant::now())),
                Err(err) => log::warn!("desktop: not started: {err}"),
            }
        }
        if !want && let Some((mut process, _)) = child.take() {
            let _ = process.kill();
            let _ = process.wait();
            give_taskbar_back();
            ended = 0;
        }
    }
    if let Some((mut process, _)) = child {
        let _ = process.kill();
        let _ = process.wait();
        give_taskbar_back();
    }
}

/// Starts this exe as the desktop, in the job that ends it with Arke.
fn start() -> std::io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(crate::desk::ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn()?;
    crate::platform::sys::end_with_arke(&child);
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_ending_again_and_again_waits_longer() {
        assert_eq!(pause_after(1), Duration::from_secs(2));
        assert_eq!(pause_after(2), Duration::from_secs(10));
        assert_eq!(pause_after(5), Duration::from_secs(60));
    }
}
