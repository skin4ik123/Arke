//! The Windows key alone opens Arke's launcher while Arke's taskbar is shown, as it opens Start
//! with Windows' taskbar. Every Windows key shortcut (Win+E, Win+D, Win+L, Win+arrows...) is left
//! to Windows: the launcher opens only when the key went down and up with no other key between.
//!
//! A low-level keyboard hook on a thread of its own sees the keys. When the Windows key comes up
//! alone, the hook holds that key-up back and, once it has returned, sends an unassigned key
//! (`0xE8`, as Arke's Win+E hook and AutoHotkey do) and then the key-up: Windows sees a shortcut
//! with a key it does nothing for, so Start doesn't open, and the launcher does. Keys the hook
//! itself sent, and any other program's sent keys, go straight on. Nothing typed is recorded: the
//! hook remembers only whether a Windows key is down and whether another key came since.
//!
//! Windows removes a low-level hook that answers late, so the hook does nothing slow, its thread
//! runs at time-critical priority (it sleeps between keys), and it is installed again every few
//! minutes.

use std::cell::Cell;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, MSG, PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
/// An unassigned key: sent with the Windows key down, Windows takes it for a shortcut that does
/// nothing.
const VK_MASK: u16 = 0xE8;

/// The message the hook posts its thread to send the keys, once it has returned.
const WM_MASK: u32 = WM_APP + 7;

/// How often the hook is installed again: Windows takes a hook away without a word when it once
/// answered too slowly (a busy computer), and the Windows key would open Windows' own Start
/// until then.
const REINSTALL_MS: u32 = 30 * 1000;

/// What the hook knows of the keys: a Windows key is down, and nothing else came since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Keys {
    win: Option<u32>,
    alone: bool,
    /// When the Windows key last went down (or repeated), in the events' milliseconds.
    last: u32,
}

/// A Windows key going down this long after its last down is a new press, not a repeat: its
/// key-up was lost (Win+L locks before it comes, a secure desktop takes it).
const NEW_PRESS_MS: u32 = 1500;

/// What the hook does with a key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Let it go on.
    Pass,
    /// The Windows key came up alone: hold its key-up back (sent again after the mask key) and
    /// open the launcher.
    Launch(u32),
}

/// The hook's decision for key `vk` going down or up at `time` (the event's milliseconds), given
/// what it knew; the new state.
fn decide(keys: Keys, vk: u32, down: bool, time: u32) -> (Keys, Verdict) {
    let is_win = vk == VK_LWIN || vk == VK_RWIN;
    let fresh = Keys {
        win: Some(vk),
        alone: true,
        last: time,
    };
    match (is_win, down, keys.win) {
        // A Windows key goes down.
        (true, true, None) => (fresh, Verdict::Pass),
        // Its repeats leave it as it is; long after, it is a press of its own.
        (true, true, Some(held)) if held == vk => {
            if time.wrapping_sub(keys.last) > NEW_PRESS_MS {
                (fresh, Verdict::Pass)
            } else {
                (Keys { last: time, ..keys }, Verdict::Pass)
            }
        }
        // The other Windows key long after the last down of the one held: that one's key-up was
        // lost; a press of its own.
        (true, true, Some(_)) if time.wrapping_sub(keys.last) > NEW_PRESS_MS => {
            (fresh, Verdict::Pass)
        }
        // The other Windows key too, or any other key while a Windows key is down: a shortcut,
        // not the key alone.
        (_, true, Some(_)) => (
            Keys {
                alone: false,
                ..keys
            },
            Verdict::Pass,
        ),
        (true, false, Some(held)) if held == vk => {
            let verdict = if keys.alone {
                Verdict::Launch(vk)
            } else {
                Verdict::Pass
            };
            (Keys::default(), verdict)
        }
        (true, false, _) => (Keys::default(), Verdict::Pass),
        (false, _, _) => (keys, Verdict::Pass),
    }
}

thread_local! {
    static KEYS: Cell<Keys> = const {
        Cell::new(Keys {
            win: None,
            alone: false,
            last: 0,
        })
    };
    static THREAD: Cell<u32> = const { Cell::new(0) };
    static SINK: Cell<Option<flume::Sender<()>>> = const { Cell::new(None) };
}

/// Starts following the Windows key; a press of it alone arrives on the returned channel.
pub fn watch_start_key() -> flume::Receiver<()> {
    let (tx, rx) = flume::unbounded();
    crate::spawn_thread("start-key", move || {
        if let Err(err) = run(tx) {
            log::warn!("taskbar: the Windows key opens Windows' Start: {err}");
        }
    });
    rx
}

fn install() -> windows::core::Result<HHOOK> {
    // SAFETY: this exe's module; the hook procedure lives as long as the process.
    let module = unsafe { GetModuleHandleW(None) }.ok();
    // SAFETY: as above; the hook is called on this thread, which runs a message loop.
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module.map(Into::into), 0) }
}

fn run(launches: flume::Sender<()>) -> windows::core::Result<()> {
    // SAFETY: plain Win32 call: a handle to this thread.
    let me = unsafe { GetCurrentThread() };
    // SAFETY: this thread's own priority; it sleeps between keys.
    let _ = unsafe { SetThreadPriority(me, THREAD_PRIORITY_TIME_CRITICAL) };
    // SAFETY: plain Win32 call.
    THREAD.with(|t| t.set(unsafe { GetCurrentThreadId() }));
    SINK.with(|s| s.set(Some(launches)));
    let mut hook = install()?;
    // SAFETY: a thread timer (no window); WM_TIMER arrives in this loop.
    let timer = unsafe { SetTimer(None, 0, REINSTALL_MS, None) };
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_MASK => {
                let vk = u16::try_from(msg.wParam.0).unwrap_or(0);
                send_mask_and_release(vk);
            }
            WM_TIMER if msg.wParam.0 == timer => {
                // The new hook first, then the old one goes: no key slips between them.
                if let Ok(fresh) = install() {
                    // SAFETY: the hook installed before, removed once.
                    let _ = unsafe { UnhookWindowsHookEx(hook) };
                    hook = fresh;
                }
            }
            // SAFETY: msg was filled in by GetMessageW.
            _ => unsafe {
                DispatchMessageW(&raw const msg);
            },
        }
    }
    // SAFETY: the hook installed above, removed once.
    let _ = unsafe { UnhookWindowsHookEx(hook) };
    Ok(())
}

/// The hook.
///
/// # Safety
///
/// Called by Windows on the hook's thread with a `KBDLLHOOKSTRUCT` for `HC_ACTION`.
unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = u32::try_from(wparam.0).unwrap_or(0);
        let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
        // Sent keys (the hook's own, another program's) go straight on; one sent while a
        // Windows key is held makes it a shortcut all the same.
        if info.flags.0 & LLKHF_INJECTED.0 != 0 {
            if down {
                KEYS.with(|k| {
                    let keys = k.get();
                    if keys.win.is_some() {
                        k.set(Keys {
                            alone: false,
                            ..keys
                        });
                    }
                });
            }
        } else {
            let up = matches!(message, WM_KEYUP | WM_SYSKEYUP);
            if down || up {
                let (keys, verdict) = decide(KEYS.with(Cell::get), info.vkCode, down, info.time);
                KEYS.with(|k| k.set(keys));
                if let Verdict::Launch(vk) = verdict {
                    let thread = THREAD.with(Cell::get);
                    // SAFETY: posts to this hook's own thread; nothing is waited for.
                    let posted = unsafe {
                        PostThreadMessageW(thread, WM_MASK, WPARAM(vk as usize), LPARAM(0))
                    };
                    if posted.is_ok() {
                        let sink = SINK.with(Cell::take);
                        if let Some(tx) = &sink {
                            let _ = tx.send(());
                        }
                        SINK.with(|s| s.set(sink));
                        // Held back: sent again after the mask key.
                        return LRESULT(1);
                    }
                }
            }
        }
    }
    // SAFETY: passes the event on to the other hooks.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The mask key, then the Windows key `vk` released: Windows sees a shortcut it does nothing
/// for, not the key alone.
fn send_mask_and_release(vk: u16) {
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS::default()
                },
                ..Default::default()
            },
        },
    };
    let inputs = [key(VK_MASK, false), key(VK_MASK, true), key(vk, true)];
    // SAFETY: fully initialised keyboard inputs, their size passed.
    let _ = unsafe { SendInput(&inputs, i32::try_from(size_of::<INPUT>()).unwrap_or(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_keys(events: &[(u32, bool)]) -> Vec<Verdict> {
        let timed: Vec<(u32, bool, u32)> = events
            .iter()
            .zip((0..).map(|n| n * 30))
            .map(|(&(vk, down), time)| (vk, down, time))
            .collect();
        run_timed(&timed)
    }

    fn run_timed(events: &[(u32, bool, u32)]) -> Vec<Verdict> {
        let mut keys = Keys::default();
        events
            .iter()
            .map(|&(vk, down, time)| {
                let (next, verdict) = decide(keys, vk, down, time);
                keys = next;
                verdict
            })
            .collect()
    }

    #[test]
    fn a_press_after_a_lost_key_up_opens_the_launcher() {
        // Win+L: the Windows key's up is lost while the computer locks. The next press, after
        // the unlock, is a press of its own.
        let verdicts = run_timed(&[
            (VK_LWIN, true, 0),
            (0x4C, true, 50),
            (0x4C, false, 80),
            (VK_LWIN, true, 20_000),
            (VK_LWIN, false, 20_100),
        ]);
        assert_eq!(verdicts.last(), Some(&Verdict::Launch(VK_LWIN)));
        // The other Windows key after the lock: the same.
        let verdicts = run_timed(&[
            (VK_LWIN, true, 0),
            (0x4C, true, 50),
            (VK_RWIN, true, 20_000),
            (VK_RWIN, false, 20_100),
        ]);
        assert_eq!(verdicts.last(), Some(&Verdict::Launch(VK_RWIN)));
    }

    #[test]
    fn the_windows_key_alone_opens_the_launcher() {
        let verdicts = run_keys(&[(VK_LWIN, true), (VK_LWIN, true), (VK_LWIN, false)]);
        assert_eq!(verdicts.last(), Some(&Verdict::Launch(VK_LWIN)));
    }

    #[test]
    fn a_shortcut_is_left_to_windows() {
        // Win+E.
        let verdicts = run_keys(&[
            (VK_LWIN, true),
            (0x45, true),
            (0x45, false),
            (VK_LWIN, false),
        ]);
        assert!(verdicts.iter().all(|v| *v == Verdict::Pass));
        // Both Windows keys.
        let verdicts = run_keys(&[(VK_LWIN, true), (VK_RWIN, true), (VK_RWIN, false)]);
        assert!(verdicts.iter().all(|v| *v == Verdict::Pass));
        // A key up seen without its down (the hook installed meanwhile).
        assert_eq!(run_keys(&[(VK_RWIN, false)]), [Verdict::Pass]);
    }
}
