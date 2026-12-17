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
//! runs at time-critical priority (it sleeps between keys), and it is installed again every half
//! minute.
//!
//! Keys another program sent (a keyboard layout switcher, a remote control) count as typed: a
//! Windows key it passes on alone opens the launcher too. Arke's own sent keys carry
//! [`ARKE_KEYS`] and go straight on.
//!
//! Whatever still opens Windows' Start (the hook taken away until it is put back, Ctrl+Esc, a
//! program sending the key in a way the hook can't see) is closed as soon as it comes to the
//! front, and the launcher opens instead, unless Arke itself opened Start (its launcher's
//! "Windows' Start").

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, FindWindowExW, GetMessageW,
    HC_ACTION, HHOOK, IsWindowVisible, KBDLLHOOKSTRUCT, KillTimer, LLKHF_INJECTED, MSG,
    PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER,
};
use windows::core::{PCWSTR, w};

const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_TAB: u32 = 0x09;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_ESCAPE: u16 = 0x1B;

/// Marks the keys Arke sends (their `dwExtraInfo`): the hook lets them go straight on, and
/// takes every other program's sent keys for typed ones.
pub const ARKE_KEYS: usize = 0x4152_4B45;

/// Whether the Windows key and Windows' Start are the launcher's: while Arke's taskbar is shown.
static TAKEN: AtomicBool = AtomicBool::new(true);

/// Until when (`GetTickCount64`) Windows' Start may stay open: Arke opened it itself.
static START_LET_UNTIL: AtomicU64 = AtomicU64::new(0);

/// How long after Arke opened Windows' Start it is left open when it comes to the front.
const START_LET_MS: u64 = 3000;

/// The Windows key and Windows' Start are the launcher's (`true`, Arke's taskbar is shown) or
/// Windows' again (`false`, Windows' taskbar is back).
pub fn take_start_key(taken: bool) {
    TAKEN.store(taken, Ordering::Relaxed);
}

/// Arke opens Windows' Start itself: it is left open.
pub fn let_windows_start_open() {
    // SAFETY: plain Win32 call.
    let now = unsafe { GetTickCount64() };
    START_LET_UNTIL.store(now + START_LET_MS, Ordering::Relaxed);
}
/// An unassigned key: sent with the Windows key down, Windows takes it for a shortcut that does
/// nothing.
const VK_MASK: u16 = 0xE8;

/// The message the hook posts its thread to send the keys, once it has returned.
const WM_MASK: u32 = WM_APP + 7;

/// The message the hook posts its thread to send the mask key alone (Win+Tab: the Windows key's
/// up then belongs to a shortcut and doesn't open Start).
const WM_MASK_ONLY: u32 = WM_APP + 8;

/// How often the hook is installed again: Windows takes a hook away without a word when it once
/// answered too slowly (a busy computer), and the Windows key would open Windows' own Start
/// until then.
const REINSTALL_MS: u32 = 30 * 1000;

/// What the hook knows of the keys: a Windows key is down, and nothing else came since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a key held or a shortcut under way: what the hook has to remember"
)]
struct Keys {
    win: Option<u32>,
    alone: bool,
    /// When the Windows key last went down (or repeated), in the events' milliseconds.
    last: u32,
    /// Tab went down with a Windows key (the overview) and its up is held back too.
    tab: bool,
    /// An Alt key is down.
    alt: bool,
    /// A Shift key is down (Alt+Shift+Tab goes back).
    shift: bool,
    /// Alt+Tab is choosing a window (Prostor's switcher), until Alt comes up or Esc.
    switching: bool,
    /// Esc went down to cancel the switcher, and its up is held back too.
    esc: bool,
    /// A Ctrl key is down (Win+Ctrl+number: the button's last window).
    ctrl: bool,
    /// The digit key that went down with a Windows key (Win+1...): its repeats and up are held
    /// back too.
    digit: Option<u32>,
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
    /// Win+Tab: hold the Tab back, send the mask key (so the Windows key's up is a shortcut's,
    /// not Start's) and open Arke's overview of the windows instead of Windows' Task View.
    Overview,
    /// Hold it back (Tab's repeats and its up after Win+Tab).
    Swallow,
    /// Alt+Tab (`back`: with Shift): hold the Tab back and step Prostor's switcher; the `first`
    /// of a press of Alt also sends the mask key, so Alt's up is a shortcut's and no program's
    /// menu bar takes the keys.
    Switch { back: bool, first: bool },
    /// Alt came up while switching: the chosen window comes forward; the key goes on.
    SwitchEnd,
    /// Esc while switching: the switcher closes, nothing chosen; the key is held back.
    SwitchCancel,
    /// Win+1 to Win+9 and Win+0: hold the digit back, send the mask key, and act on Prostor's
    /// button in that place, as Windows does on its taskbar's.
    Number {
        n: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
    },
}

/// Alt+Tab, Prostor's switcher (`decide`'s first look): the keys it takes and the state of Alt
/// and Shift. `None`: not its key, or it goes on to `decide`.
fn decide_switch(keys: Keys, vk: u32, down: bool) -> (Keys, Option<Verdict>) {
    match vk {
        VK_LSHIFT | VK_RSHIFT => (
            Keys {
                shift: down,
                ..keys
            },
            None,
        ),
        VK_LCONTROL | VK_RCONTROL => (Keys { ctrl: down, ..keys }, None),
        VK_LMENU | VK_RMENU if down => (Keys { alt: true, ..keys }, None),
        VK_LMENU | VK_RMENU => {
            let verdict = keys.switching.then_some(Verdict::SwitchEnd);
            let keys = Keys {
                alt: false,
                switching: false,
                ..keys
            };
            (keys, verdict)
        }
        // With a Windows key it is Win+Tab's (the overview).
        VK_TAB if keys.alt && keys.win.is_none() => {
            if down {
                let verdict = Verdict::Switch {
                    back: keys.shift,
                    first: !keys.switching,
                };
                (
                    Keys {
                        switching: true,
                        ..keys
                    },
                    Some(verdict),
                )
            } else if keys.switching {
                (keys, Some(Verdict::Swallow))
            } else {
                (keys, None)
            }
        }
        k if k == u32::from(VK_ESCAPE) && down && keys.switching => (
            Keys {
                switching: false,
                esc: true,
                ..keys
            },
            Some(Verdict::SwitchCancel),
        ),
        k if k == u32::from(VK_ESCAPE) && !down && keys.esc => {
            (Keys { esc: false, ..keys }, Some(Verdict::Swallow))
        }
        _ => (keys, None),
    }
}

/// Win+1 ... Win+0, the top row's digits (Windows' own shortcuts for its taskbar's buttons):
/// `None` when `vk` isn't one of them with a Windows key down (nor the up of one taken).
fn decide_digit(keys: Keys, vk: u32, down: bool) -> Option<(Keys, Verdict)> {
    if !(0x30..=0x39).contains(&vk) {
        return None;
    }
    if down && keys.win.is_some() {
        if keys.digit == Some(vk) {
            return Some((keys, Verdict::Swallow));
        }
        let n = if vk == 0x30 { 10 } else { (vk - 0x30) as u8 };
        let verdict = Verdict::Number {
            n,
            shift: keys.shift,
            ctrl: keys.ctrl,
            alt: keys.alt,
        };
        let keys = Keys {
            alone: false,
            digit: Some(vk),
            ..keys
        };
        return Some((keys, verdict));
    }
    (!down && keys.digit == Some(vk)).then_some((
        Keys {
            digit: None,
            ..keys
        },
        Verdict::Swallow,
    ))
}

/// The hook's decision for key `vk` going down or up at `time` (the event's milliseconds), given
/// what it knew; the new state.
fn decide(keys: Keys, vk: u32, down: bool, time: u32) -> (Keys, Verdict) {
    let (keys, switch) = decide_switch(keys, vk, down);
    if let Some(verdict) = switch {
        return (keys, verdict);
    }
    if let Some(digit) = decide_digit(keys, vk, down) {
        return digit;
    }
    if vk == VK_TAB {
        if down && keys.win.is_some() {
            let verdict = if keys.tab {
                Verdict::Swallow
            } else {
                Verdict::Overview
            };
            let keys = Keys {
                alone: false,
                tab: true,
                ..keys
            };
            return (keys, verdict);
        }
        if !down && keys.tab {
            return (Keys { tab: false, ..keys }, Verdict::Swallow);
        }
    }
    let is_win = vk == VK_LWIN || vk == VK_RWIN;
    let fresh = Keys {
        win: Some(vk),
        alone: true,
        last: time,
        ..keys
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
            let rest = Keys {
                win: None,
                alone: false,
                last: 0,
                ..keys
            };
            (rest, verdict)
        }
        (true, false, _) => (
            Keys {
                win: None,
                alone: false,
                last: 0,
                ..keys
            },
            Verdict::Pass,
        ),
        (false, _, _) => (keys, Verdict::Pass),
    }
}

thread_local! {
    static KEYS: Cell<Keys> = const {
        Cell::new(Keys {
            win: None,
            alone: false,
            last: 0,
            tab: false,
            alt: false,
            shift: false,
            switching: false,
            esc: false,
            ctrl: false,
            digit: None,
        })
    };
    static THREAD: Cell<u32> = const { Cell::new(0) };
    /// The timer that looks whether Start came with Windows' search (0: none set).
    static START_CHECK: Cell<usize> = const { Cell::new(0) };
    static SINK: Cell<Option<flume::Sender<StartKey>>> = const { Cell::new(None) };
}

/// What the Windows key asks Arke for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartKey {
    /// The key alone: the launcher.
    Launcher,
    /// Win+Tab: the overview of the windows.
    Overview,
    /// Alt+Tab (again): Prostor's switcher, a step on.
    Switch {
        /// Alt+Shift+Tab: a step back.
        back: bool,
        /// The first Tab of this press of Alt: a switcher left from before (its Alt's up lost)
        /// is over.
        first: bool,
    },
    /// Alt came up: the window chosen comes forward.
    SwitchEnd,
    /// Esc with Alt held: the switcher closes, nothing chosen.
    SwitchCancel,
    /// A key of those that switch the keyboard language came up (Alt+Shift, Ctrl+Shift,
    /// Win+Space): the language of the window in front is read at once, not at the next look.
    InputKeys,
    /// Win+1 to Win+9, Win+0: the taskbar button in place `n` (from 1; 0 is the tenth): its app
    /// started or its windows brought forward in turn; with Shift a new one started, with Ctrl
    /// its last window, with Alt its menu.
    Number {
        /// The button's place, from 1 at the left; 10 for Win+0.
        n: u8,
        /// Shift was held: a new one of the app.
        shift: bool,
        /// Ctrl was held: its window used last.
        ctrl: bool,
        /// Alt was held: its menu.
        alt: bool,
    },
}

/// Whether `vk` is one of the keys Windows' shortcuts that switch the keyboard language end with:
/// Shift, Alt, Ctrl (either side), the space bar (Win+Space) and the grave accent (Ctrl+`, some
/// set it up).
const fn ends_language_switch(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x20 | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0xC0
    )
}

/// Starts following the Windows key; a press of it alone, and Win+Tab, arrive on the returned
/// channel.
pub fn watch_start_key() -> flume::Receiver<StartKey> {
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

fn run(launches: flume::Sender<StartKey>) -> windows::core::Result<()> {
    // SAFETY: plain Win32 call: a handle to this thread.
    let me = unsafe { GetCurrentThread() };
    // SAFETY: this thread's own priority; it sleeps between keys.
    let _ = unsafe { SetThreadPriority(me, THREAD_PRIORITY_TIME_CRITICAL) };
    // SAFETY: plain Win32 call.
    THREAD.with(|t| t.set(unsafe { GetCurrentThreadId() }));
    SINK.with(|s| s.set(Some(launches)));
    let mut hook = install()?;
    // SAFETY: an out-of-context hook: Windows posts the events to this thread, which pumps
    // messages, and calls `on_foreground` from it; nothing is loaded into other processes.
    let foreground = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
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
            WM_MASK_ONLY => send_keys(&[(VK_MASK, false), (VK_MASK, true)]),
            WM_TIMER if msg.wParam.0 != 0 && msg.wParam.0 == START_CHECK.with(Cell::get) => {
                START_CHECK.with(|c| c.set(0));
                // SAFETY: the thread timer set by `on_foreground`, killed once.
                let _ = unsafe { KillTimer(None, msg.wParam.0) };
                if start_is_shown() {
                    replace_windows_start();
                }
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
    if !foreground.is_invalid() {
        // SAFETY: the event hook set above, removed once.
        let _ = unsafe { UnhookWinEvent(foreground) };
    }
    Ok(())
}

/// Whether an Alt key is down now, as Windows has it.
fn alt_is_down() -> bool {
    // SAFETY: plain Win32 call with a virtual key code.
    unsafe { GetAsyncKeyState(0x12) < 0 }
}

/// The launcher (or the overview) is asked for.
fn launch(what: StartKey) {
    let sink = SINK.with(Cell::take);
    if let Some(tx) = &sink {
        let _ = tx.send(what);
    }
    SINK.with(|s| s.set(sink));
}

/// The hook.
///
/// # Safety
///
/// Called by Windows on the hook's thread with a `KBDLLHOOKSTRUCT` for `HC_ACTION`.
unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() && TAKEN.load(Ordering::Relaxed) {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = u32::try_from(wparam.0).unwrap_or(0);
        let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
        let up = matches!(message, WM_KEYUP | WM_SYSKEYUP);
        // Arke's own sent keys go straight on; one sent while a Windows key is held makes it a
        // shortcut all the same. Another program's count as typed.
        if info.flags.0 & LLKHF_INJECTED.0 != 0 && info.dwExtraInfo == ARKE_KEYS {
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
        } else if down || up {
            let mut known = KEYS.with(Cell::get);
            // An Alt whose key-up never came (the secure desktop took it, the hook was being put
            // back): a Tab with no Alt down is typed, whatever the hook last heard.
            if info.vkCode == VK_TAB && known.alt && !alt_is_down() {
                known = Keys {
                    alt: false,
                    switching: false,
                    ..known
                };
            }
            let (keys, verdict) = decide(known, info.vkCode, down, info.time);
            KEYS.with(|k| k.set(keys));
            if let Verdict::Launch(vk) = verdict {
                let thread = THREAD.with(Cell::get);
                // SAFETY: posts to this hook's own thread; nothing is waited for.
                let posted =
                    unsafe { PostThreadMessageW(thread, WM_MASK, WPARAM(vk as usize), LPARAM(0)) };
                if posted.is_ok() {
                    launch(StartKey::Launcher);
                    // Held back: sent again after the mask key.
                    return LRESULT(1);
                }
            }
            match verdict {
                Verdict::Overview => {
                    let thread = THREAD.with(Cell::get);
                    // SAFETY: posts to this hook's own thread; nothing is waited for.
                    let _ =
                        unsafe { PostThreadMessageW(thread, WM_MASK_ONLY, WPARAM(0), LPARAM(0)) };
                    launch(StartKey::Overview);
                    return LRESULT(1);
                }
                Verdict::Swallow => return LRESULT(1),
                Verdict::Number {
                    n,
                    shift,
                    ctrl,
                    alt,
                } => {
                    let thread = THREAD.with(Cell::get);
                    // SAFETY: posts to this hook's own thread; nothing is waited for.
                    let _ =
                        unsafe { PostThreadMessageW(thread, WM_MASK_ONLY, WPARAM(0), LPARAM(0)) };
                    launch(StartKey::Number {
                        n,
                        shift,
                        ctrl,
                        alt,
                    });
                    return LRESULT(1);
                }
                Verdict::Switch { back, first } => {
                    if first {
                        let thread = THREAD.with(Cell::get);
                        // SAFETY: posts to this hook's own thread; nothing is waited for.
                        let _ = unsafe {
                            PostThreadMessageW(thread, WM_MASK_ONLY, WPARAM(0), LPARAM(0))
                        };
                    }
                    launch(StartKey::Switch { back, first });
                    return LRESULT(1);
                }
                Verdict::SwitchEnd => launch(StartKey::SwitchEnd),
                Verdict::SwitchCancel => {
                    launch(StartKey::SwitchCancel);
                    return LRESULT(1);
                }
                Verdict::Pass | Verdict::Launch(_) => {}
            }
            if up && ends_language_switch(info.vkCode) {
                launch(StartKey::InputKeys);
            }
        }
    }
    // SAFETY: passes the event on to the other hooks.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// A window came to the front: when it is Windows' Start and Arke didn't open it, it is closed
/// and the launcher opens. Windows 10 puts its search box in front with Start: Start is looked
/// for a moment later (it is still coming), and a search opened alone is left alone.
///
/// # Safety
///
/// Called by Windows for the event hook `run` set, on that thread.
unsafe extern "system" fn on_foreground(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if !TAKEN.load(Ordering::Relaxed) || start_let_open() {
        return;
    }
    match shell_part(hwnd) {
        Some(ShellPart::Start) => replace_windows_start(),
        Some(ShellPart::Search) if START_CHECK.with(Cell::get) == 0 => {
            // SAFETY: a thread timer (no window); WM_TIMER arrives in `run`'s loop.
            let check = unsafe { SetTimer(None, 0, START_CHECK_MS, None) };
            START_CHECK.with(|c| c.set(check));
        }
        _ => {}
    }
}

/// How long after Windows' search came to the front Start is looked for.
const START_CHECK_MS: u32 = 250;

/// Whether Arke opened Windows' Start a moment ago.
fn start_let_open() -> bool {
    // SAFETY: plain Win32 call.
    let now = unsafe { GetTickCount64() };
    now < START_LET_UNTIL.load(Ordering::Relaxed)
}

/// When Windows' Start was last closed for the launcher (`GetTickCount64`).
static REPLACED_AT: AtomicU64 = AtomicU64::new(0);

/// Windows' Start, opened anyway: closed, and the launcher opens. Once for one opening: Start
/// seen again while it closes would ask for the launcher again, which closes it.
fn replace_windows_start() {
    if !TAKEN.load(Ordering::Relaxed) || start_let_open() {
        return;
    }
    // SAFETY: plain Win32 call.
    let now = unsafe { GetTickCount64() };
    if now.saturating_sub(REPLACED_AT.load(Ordering::Relaxed)) < START_LET_MS {
        return;
    }
    REPLACED_AT.store(now, Ordering::Relaxed);
    log::info!("taskbar: Windows' Start opened; the launcher instead");
    send_keys(&[(VK_ESCAPE, false), (VK_ESCAPE, true)]);
    launch(StartKey::Launcher);
}

/// The parts of Windows' shell that Start shows as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellPart {
    /// Start itself (Windows 10 1903 and later, Windows 11).
    Start,
    /// Windows' search, which Windows 10 brings to the front with Start.
    Search,
}

/// Which part of Windows' shell `hwnd` is, if any.
fn shell_part(hwnd: HWND) -> Option<ShellPart> {
    if super::tasks::class_of(hwnd) != "Windows.UI.Core.CoreWindow" {
        return None;
    }
    let program = super::tasks::program_of(super::tasks::process_of(hwnd))?;
    let name = program.file_name()?.to_string_lossy().to_ascii_lowercase();
    match name.as_str() {
        "startmenuexperiencehost.exe" => Some(ShellPart::Start),
        "searchapp.exe" | "searchhost.exe" | "searchui.exe" => Some(ShellPart::Search),
        _ => None,
    }
}

/// Whether Windows' Start is open: its window shown, not cloaked (Windows keeps it ready,
/// cloaked, while closed).
fn start_is_shown() -> bool {
    let mut after: Option<HWND> = None;
    loop {
        // SAFETY: reads only the static class name; `after` came from this loop.
        let Ok(next) = (unsafe {
            FindWindowExW(
                None,
                after,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
        }) else {
            return false;
        };
        if next.is_invalid() {
            return false;
        }
        if shell_part(next) == Some(ShellPart::Start) {
            let mut cloaked = 0u32;
            // SAFETY: `cloaked` outlives the call; the attribute is a u32.
            let read = unsafe {
                DwmGetWindowAttribute(
                    next,
                    DWMWA_CLOAKED,
                    (&raw mut cloaked).cast(),
                    u32::try_from(size_of::<u32>()).unwrap_or(4),
                )
            };
            // SAFETY: plain Win32 call on a window FindWindowExW gave.
            let visible = unsafe { IsWindowVisible(next) }.as_bool();
            if visible && read.is_ok() && cloaked == 0 {
                return true;
            }
        }
        after = Some(next);
    }
}

/// The mask key, then the Windows key `vk` released: Windows sees a shortcut it does nothing
/// for, not the key alone.
fn send_mask_and_release(vk: u16) {
    send_keys(&[(VK_MASK, false), (VK_MASK, true), (vk, true)]);
}

/// Sends `keys` (each pressed or released), marked as Arke's.
fn send_keys(keys: &[(u16, bool)]) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, up)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS::default()
                    },
                    dwExtraInfo: ARKE_KEYS,
                    ..Default::default()
                },
            },
        })
        .collect();
    // SAFETY: fully initialised keyboard inputs, their size passed.
    let _ = unsafe { SendInput(&inputs, i32::try_from(size_of::<INPUT>()).unwrap_or(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Win+1 acts on the first button and takes the digit (Windows' taskbar mustn't start its
    /// own first program too); its repeats and up are held back; Win+Shift+0 is the tenth with
    /// Shift; a digit without a Windows key is typing.
    #[test]
    fn win_and_a_digit_act_on_a_button() {
        let verdicts = run_keys(&[
            (VK_LWIN, true),
            (0x31, true),
            (0x31, true),
            (0x31, false),
            (VK_LWIN, false),
        ]);
        let one = Verdict::Number {
            n: 1,
            shift: false,
            ctrl: false,
            alt: false,
        };
        assert_eq!(
            verdicts,
            [
                Verdict::Pass,
                one,
                Verdict::Swallow,
                Verdict::Swallow,
                Verdict::Pass
            ]
        );
        let verdicts = run_keys(&[(VK_LWIN, true), (VK_LSHIFT, true), (0x30, true)]);
        assert_eq!(
            verdicts[2],
            Verdict::Number {
                n: 10,
                shift: true,
                ctrl: false,
                alt: false,
            }
        );
        assert_eq!(
            run_keys(&[(0x31, true), (0x31, false)]),
            [Verdict::Pass, Verdict::Pass]
        );
    }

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

    #[test]
    fn win_tab_opens_the_overview_once_and_takes_its_tab() {
        // Win, Tab (with a repeat), Tab up, Win up.
        let verdicts = run_keys(&[
            (VK_LWIN, true),
            (VK_TAB, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_LWIN, false),
        ]);
        assert_eq!(
            verdicts,
            [
                Verdict::Pass,
                Verdict::Overview,
                Verdict::Swallow,
                Verdict::Swallow,
                // A shortcut's up (the mask key went between): not Start, not the launcher.
                Verdict::Pass,
            ]
        );
        // The Windows key up first, then Tab's: that one is held back too.
        let verdicts = run_keys(&[
            (VK_RWIN, true),
            (VK_TAB, true),
            (VK_RWIN, false),
            (VK_TAB, false),
        ]);
        assert_eq!(
            verdicts,
            [
                Verdict::Pass,
                Verdict::Overview,
                Verdict::Pass,
                Verdict::Swallow
            ]
        );
    }

    #[test]
    fn tab_alone_is_left_alone() {
        let verdicts = run_keys(&[(VK_TAB, true), (VK_TAB, false)]);
        assert!(verdicts.iter().all(|v| *v == Verdict::Pass));
        // After Win+Tab is over, a Tab is typed again.
        let verdicts = run_keys(&[
            (VK_LWIN, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_LWIN, false),
            (VK_TAB, true),
            (VK_TAB, false),
        ]);
        assert_eq!(&verdicts[4..], [Verdict::Pass, Verdict::Pass]);
    }

    /// Alt+Tab steps Prostor's switcher, each Tab held back; the first sends the mask key (so
    /// Alt's up opens no menu bar); Alt's up chooses and goes on to the program.
    #[test]
    fn alt_tab_steps_the_switcher_and_alt_up_chooses() {
        let verdicts = run_keys(&[
            (VK_LMENU, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_LMENU, false),
        ]);
        assert_eq!(
            verdicts,
            [
                Verdict::Pass,
                Verdict::Switch {
                    back: false,
                    first: true
                },
                Verdict::Swallow,
                Verdict::Switch {
                    back: false,
                    first: false
                },
                Verdict::Swallow,
                Verdict::SwitchEnd,
            ]
        );
    }

    /// Alt+Shift+Tab goes back; Esc cancels (its key held back), and Alt's up then chooses
    /// nothing; a Tab after is typed.
    #[test]
    fn alt_shift_tab_goes_back_and_esc_cancels() {
        let verdicts = run_keys(&[
            (VK_RMENU, true),
            (VK_LSHIFT, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (u32::from(VK_ESCAPE), true),
            (u32::from(VK_ESCAPE), false),
            (VK_LSHIFT, false),
            (VK_RMENU, false),
            (VK_TAB, true),
        ]);
        assert_eq!(
            verdicts,
            [
                Verdict::Pass,
                Verdict::Pass,
                Verdict::Switch {
                    back: true,
                    first: true
                },
                Verdict::Swallow,
                Verdict::SwitchCancel,
                Verdict::Swallow,
                Verdict::Pass,
                Verdict::Pass,
                Verdict::Pass,
            ]
        );
    }

    /// With a Windows key held, Tab is Win+Tab's (the overview), Alt or not.
    #[test]
    fn win_alt_tab_is_the_overview() {
        let verdicts = run_keys(&[(VK_LMENU, true), (VK_LWIN, true), (VK_TAB, true)]);
        assert_eq!(verdicts[2], Verdict::Overview);
    }
}
