//! The overview of the windows (Win+Tab), as macOS's Mission Control shows them: every window
//! flies from where it is to its place in a tidy grid of live pictures, over the dimmed
//! wallpaper; a click (or Enter) flies the chosen one back to its place and brings it to the
//! front, and Esc, Win+Tab again or a click beside the pictures flies them all back. One overview
//! per screen, with that screen's windows; a minimized window comes out of its taskbar button and
//! goes back into it.
//!
//! The pictures are DWM thumbnails: the compositor draws them, live, at no cost here, and each
//! frame of the flight only moves their rectangles. They lie above the overview's own drawing, so
//! the titles go under the pictures and the ring of the one under the pointer around it.
//!
//! The flight starts with the pictures exactly over their windows and the overview still
//! clear, so nothing jumps: the windows seem to lift off the screen as the wallpaper comes up
//! behind them. Closing, they land on their windows as the wallpaper goes.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseMoveEvent, ParentElement as _, Render, RenderImage,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div, img, point, px, rgb, size,
};
use rust_i18n::t;

use super::Shared;
use crate::desk::DeskPicture;
use crate::platform::desk::{self as shell_desk, Preview, Screen, WindowPlace};
use crate::platform::types::WindowRef;
use crate::theme::{self, UiFont as _};

/// A rectangle in pixels: left, top, right, bottom.
type Rect = (i32, i32, i32, i32);

/// A window found for the overview: its title, its app's icon and where it is.
type Found = (
    WindowRef,
    SharedString,
    Option<Arc<RenderImage>>,
    WindowPlace,
);

/// A window for the grid: its size, and the centre of where it is.
type Item = ((i32, i32), (i32, i32));

/// The flight out to the grid, on [`crate::motion::spring_soft`].
const FLY: Duration = Duration::from_millis(440);
/// The flight back.
const BACK: Duration = Duration::from_millis(340);

/// The pictures are never drawn bigger than this share of their windows: even one window moves
/// visibly into the overview.
const MOST: f32 = 0.88;

/// Room around the grid, between pictures, and under each for its title, at 100 % (logical
/// pixels).
const MARGIN: f32 = 48.;
const GAP: f32 = 28.;
const LABEL: f32 = 34.;

/// The ring around the picture under the pointer, outside it (logical pixels).
const RING: f32 = 3.;

/// The overview while it is open: its windows, one per screen.
pub(super) struct Session {
    /// The window in front before it opened: the keys go back to it when none is chosen.
    before: Option<WindowRef>,
    /// Closing since, and the window chosen (brought to the front).
    closing: Option<(Instant, Option<WindowRef>)>,
    views: Vec<WindowHandle<Overview>>,
    /// The views' own windows: one of them taking the keys from another isn't leaving.
    mine: Vec<WindowRef>,
}

impl Session {
    /// Closed, or as good as: the flight back is over.
    fn over(&self) -> bool {
        self.closing
            .is_some_and(|(at, _)| at.elapsed() >= BACK || !crate::motion::enabled())
    }
}

/// The overview, shared by its views and the taskbars.
pub(super) type Open = Rc<RefCell<Session>>;

/// Opens the overview, or closes it when it is open (Win+Tab again).
pub(super) fn toggle(shared: &Shared, cx: &mut App) {
    let open = shared.borrow().overview.clone();
    if let Some(open) = open.filter(|o| !o.borrow().over()) {
        if open.borrow().closing.is_none() {
            close(&open, None, cx);
        }
        return;
    }
    open_overview(shared, true, cx);
}

/// Opens the overview on every screen, with that screen's windows; with `take_keys`, the screen
/// in front takes the keyboard (Win+Tab). Alt+Tab's leaves it where it is: the key hook hears its
/// Tab, Esc and Alt, and taking the keys would make Windows see an Alt press of this process's
/// (`take_foreground`) while the user holds Alt.
fn open_overview(shared: &Shared, take_keys: bool, cx: &mut App) {
    let (tasks, bars) = {
        let shared = shared.borrow();
        let bars: Vec<_> = shared.bars.iter().map(|(_, bar)| *bar).collect();
        (shared.tasks.clone(), bars)
    };
    let before = shell_desk::foreground();
    // The windows, back to front: the one used last drawn last, above the others.
    let mut windows: Vec<(WindowRef, SharedString, Option<Arc<RenderImage>>)> = {
        let tasks = tasks.read(cx);
        tasks
            .windows
            .iter()
            .enumerate()
            .map(|(ix, w)| {
                let icon = tasks
                    .groups
                    .iter()
                    .find(|g| g.windows.contains(&ix))
                    .and_then(|g| tasks.icon(&g.key));
                (w.window, SharedString::from(w.title.clone()), icon)
            })
            .collect()
    };
    let recent = tasks.read(cx).recent.clone();
    let depth = |w: &WindowRef| recent.iter().position(|r| r == w).unwrap_or(usize::MAX);
    windows.sort_by_key(|(w, ..)| std::cmp::Reverse(depth(w)));
    let screens = shell_desk::screens();
    let placed: Vec<Found> = windows
        .into_iter()
        .filter_map(|(w, title, icon)| Some((w, title, icon, shell_desk::window_place(w)?)))
        .collect();
    let keys_on = before
        .and_then(shell_desk::screen_of_window)
        .or_else(shell_desk::screen_at_pointer)
        .map(|s| s.id);
    let picture = cx.try_global::<DeskPicture>().cloned();
    let session: Open = Rc::new(RefCell::new(Session {
        before,
        closing: None,
        views: Vec::new(),
        mine: Vec::new(),
    }));
    let any_windows = !placed.is_empty();
    // The screen with the keys last: none opened after it takes them away.
    let mut screens = screens;
    let has_keys = |s: &Screen| keys_on.map_or(s.primary, |id| id == s.id);
    screens.sort_by_key(has_keys);
    for screen in &screens {
        let mine: Vec<_> = placed
            .iter()
            .filter(|(.., place)| screen_of(place, &screens) == Some(screen.id))
            .cloned()
            .collect();
        let keys = take_keys && has_keys(screen);
        let empty = has_keys(screen) && !any_windows;
        if let Some(view) = open_view(screen, &mine, picture.clone(), &session, keys, empty, cx) {
            session.borrow_mut().views.push(view);
        }
    }
    if session.borrow().views.is_empty() {
        return;
    }
    log::info!(
        "overview: {} windows on {} screens",
        placed.len(),
        session.borrow().views.len()
    );
    // The taskbars stay above it, as Windows' Task View leaves them: a minimized window's picture
    // comes out from under its button.
    for bar in bars {
        let _ = bar.update(cx, |_, window, _| {
            if let Some(me) = crate::shell::window_ref(window) {
                shell_desk::keep_bar_on_top(me, true);
            }
        });
    }
    shared.borrow_mut().overview = Some(session);
}

/// Alt+Tab while Alt is held: the windows in the order they were last used (the one in front
/// first), and the one chosen.
pub(super) struct Switcher {
    order: Vec<WindowRef>,
    at: usize,
    /// The overview opened for it (Alt held a moment): the chosen one is lit there.
    shown: bool,
}

/// How long Alt+Tab is held before the overview opens for it: a quick Alt+Tab only switches to
/// the window used before, as Windows' does, with nothing flying.
const SWITCH_SHOWS_AFTER: Duration = Duration::from_millis(180);

/// Alt+Tab (`back`: Alt+Shift+Tab): a step through the windows in the order they were used. Held
/// a moment, the overview opens with the chosen one lit, and each Tab lights the next.
pub(super) fn switch(shared: &Shared, back: bool, cx: &mut App) {
    if shared.borrow().switcher.is_none() {
        let order = used_order(shared, cx);
        if order.is_empty() {
            return;
        }
        let at = if back {
            order.len() - 1
        } else {
            1.min(order.len() - 1)
        };
        shared.borrow_mut().switcher = Some(Switcher {
            order,
            at,
            shown: false,
        });
        let weak = Rc::downgrade(shared);
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SWITCH_SHOWS_AFTER).await;
            cx.update(|cx| {
                if let Some(shared) = weak.upgrade() {
                    show_switcher(&shared, cx);
                }
            });
        })
        .detach();
        return;
    }
    let lit = {
        let mut bars = shared.borrow_mut();
        let Some(switcher) = bars.switcher.as_mut() else {
            return;
        };
        let count = switcher.order.len();
        switcher.at = if back {
            (switcher.at + count - 1) % count
        } else {
            (switcher.at + 1) % count
        };
        switcher.shown.then(|| switcher.order[switcher.at])
    };
    if let Some(window) = lit {
        light(shared, window, cx);
    }
}

/// The taskbar's windows, the one in front first, then as they were last used.
fn used_order(shared: &Shared, cx: &App) -> Vec<WindowRef> {
    let tasks = shared.borrow().tasks.clone();
    let tasks = tasks.read(cx);
    let listed: Vec<WindowRef> = tasks.windows.iter().map(|w| w.window).collect();
    let mut order: Vec<WindowRef> = tasks
        .recent
        .iter()
        .copied()
        .filter(|w| listed.contains(w))
        .collect();
    for window in listed {
        if !order.contains(&window) {
            order.push(window);
        }
    }
    if let Some(front) = shell_desk::foreground()
        && let Some(ix) = order.iter().position(|w| *w == front)
    {
        let front = order.remove(ix);
        order.insert(0, front);
    }
    order
}

/// Alt+Tab held a moment: the overview opens (or the one open already is the switcher's), the
/// chosen window lit.
fn show_switcher(shared: &Shared, cx: &mut App) {
    let chosen = {
        let mut bars = shared.borrow_mut();
        let Some(switcher) = bars.switcher.as_mut().filter(|s| !s.shown) else {
            return;
        };
        switcher.shown = true;
        switcher.order[switcher.at]
    };
    let open = shared.borrow().overview.clone();
    if open.is_none_or(|o| o.borrow().over()) {
        open_overview(shared, false, cx);
    }
    light(shared, chosen, cx);
}

/// Lights `window`'s picture in the overview (on its screen; the others' light goes out).
fn light(shared: &Shared, window: WindowRef, cx: &mut App) {
    let open = shared.borrow().overview.clone();
    let Some(open) = open else {
        return;
    };
    let views = open.borrow().views.clone();
    for view in views {
        let _ = view.update(cx, |this, _, cx| {
            this.lit = this.tiles.iter().position(|t| t.window == window);
            cx.notify();
        });
    }
}

/// Alt came up: the chosen window comes forward, flying back out of the overview when it opened.
pub(super) fn switch_end(shared: &Shared, cx: &mut App) {
    let switcher = shared.borrow_mut().switcher.take();
    let Some(switcher) = switcher else {
        return;
    };
    let chosen = switcher.order[switcher.at];
    let open = shared.borrow().overview.clone();
    match open.filter(|_| switcher.shown) {
        // The picture lit is the one chosen: the pointer may have lit another than Tab did.
        Some(open) => {
            let lit = lit_window(&open, cx).unwrap_or(chosen);
            close(&open, Some(lit), cx);
        }
        None => shell_desk::bring_forward(chosen),
    }
}

/// The window whose picture is lit in the overview (by Tab or under the pointer), if any.
fn lit_window(open: &Open, cx: &App) -> Option<WindowRef> {
    let views = open.borrow().views.clone();
    views.iter().find_map(|view| {
        let this = view.read(cx).ok()?;
        this.lit
            .and_then(|ix| this.tiles.get(ix))
            .map(|tile| tile.window)
    })
}

/// Esc while Alt is held: the switcher closes, nothing chosen.
pub(super) fn switch_cancel(shared: &Shared, cx: &mut App) {
    let switcher = shared.borrow_mut().switcher.take();
    let open = shared.borrow().overview.clone();
    if let (Some(switcher), Some(open)) = (switcher, open)
        && switcher.shown
    {
        close(&open, None, cx);
    }
}

/// The screen most of `place` is on (a minimized window: where it comes back to).
fn screen_of(place: &WindowPlace, screens: &[Screen]) -> Option<isize> {
    let (left, top, right, bottom) = place.visible;
    let (x, y) = (i32::midpoint(left, right), i32::midpoint(top, bottom));
    let inside = |s: &&Screen| {
        let (l, t, r, b) = s.whole;
        (l..r).contains(&x) && (t..b).contains(&y)
    };
    screens
        .iter()
        .find(inside)
        .or_else(|| screens.iter().find(|s| s.primary))
        .map(|s| s.id)
}

/// Opens the overview's window on `screen` with its `windows`.
fn open_view(
    screen: &Screen,
    windows: &[Found],
    picture: Option<DeskPicture>,
    session: &Open,
    keys: bool,
    empty: bool,
    cx: &mut App,
) -> Option<WindowHandle<Overview>> {
    let (left, top, right, bottom) = screen.whole;
    let options = WindowOptions {
        // Placed in the screen's own pixels once it is open (`place_bar`).
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(left as f32), px(top as f32)),
            size: size(px((right - left) as f32), px((bottom - top) as f32)),
        })),
        titlebar: None,
        focus: keys,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let screen = *screen;
    let windows = windows.to_vec();
    let for_view = Rc::clone(session);
    let handle = cx
        .open_window(options, move |window, cx| {
            let me = crate::shell::window_ref(window);
            if let Some(me) = me {
                shell_desk::place_bar(me, screen.whole);
            }
            cx.new(|cx| Overview::new(&screen, me, &windows, picture, for_view, empty, window, cx))
        })
        .inspect_err(|err| log::warn!("overview: the window didn't open: {err}"))
        .ok()?;
    let _ = handle.update(cx, |this, window, cx| {
        if let Some(me) = this.me {
            session.borrow_mut().mine.push(me);
        }
        if keys {
            window.focus(&this.focus, cx);
            window.activate_window();
            if let Some(me) = this.me {
                shell_desk::take_foreground(me);
            }
        }
    });
    Some(handle)
}

/// Starts the flight back; `chosen` comes to the front, else the window in front before.
fn close(open: &Open, chosen: Option<WindowRef>, cx: &mut App) {
    let (views, before) = {
        let mut session = open.borrow_mut();
        if session.closing.is_some() {
            return;
        }
        session.closing = Some((Instant::now(), chosen));
        log::info!(
            "overview: closed{}",
            if chosen.is_some() {
                ", a window chosen"
            } else {
                ""
            }
        );
        (session.views.clone(), session.before)
    };
    // Now, while the overview still covers it: a minimized window's own coming back is under it.
    if let Some(window) = chosen.or(before) {
        shell_desk::bring_forward(window);
    }
    for view in views {
        let _ = view.update(cx, |this, _, cx| {
            this.flown = Some(this.frames_now());
            cx.notify();
        });
    }
}

/// One window in the overview.
#[derive(Clone)]
struct Tile {
    window: WindowRef,
    title: SharedString,
    icon: Option<Arc<RenderImage>>,
    /// Where the window is, in the overview's pixels (from its screen's corner).
    place: WindowPlace,
    /// Where its picture flies from and back to: the window, or its button (fitted) when it is
    /// minimized.
    home: Rect,
    /// Its place in the grid.
    spot: Rect,
    minimized: bool,
}

/// Where the overview is in its life.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Flying out, `0..1` of [`FLY`].
    Opening(f32),
    Open,
    /// Flying back, `0..1` of [`BACK`], with the window chosen.
    Closing(f32, Option<WindowRef>),
    Closed,
}

/// The overview on one screen.
pub(super) struct Overview {
    session: Open,
    me: Option<WindowRef>,
    /// The screen's corner on the virtual screen.
    origin: (i32, i32),
    tiles: Vec<Tile>,
    /// The tiles' pictures, back to front (as registered, the last above the others).
    previews: Vec<(usize, Preview, Option<Rect>)>,
    picture: Option<DeskPicture>,
    opened: Instant,
    /// Where each picture was when the flight back started (it may not have landed yet).
    flown: Option<Vec<Rect>>,
    /// The tile under the pointer or chosen with the arrows.
    lit: Option<usize>,
    /// Where the pointer first was over the overview, and whether it has moved since: a pointer
    /// resting where a picture lands doesn't light it (nor choose it with Alt+Tab's Alt).
    pointer_from: Option<gpui::Point<gpui::Pixels>>,
    pointer_moved: bool,
    /// No windows anywhere: says so.
    empty: bool,
    focus: FocusHandle,
}

impl Overview {
    fn new(
        screen: &Screen,
        me: Option<WindowRef>,
        windows: &[Found],
        picture: Option<DeskPicture>,
        session: Open,
        empty: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let origin = (screen.whole.0, screen.whole.1);
        let tiles = lay_out(screen, windows);
        let previews = match me {
            Some(me) => tiles
                .iter()
                .enumerate()
                .filter_map(|(ix, tile)| {
                    let preview = Preview::new(me, tile.window)?;
                    let part = (!tile.minimized)
                        .then(|| shown_part(&tile.place, preview.source_size()))
                        .flatten();
                    Some((ix, preview, part))
                })
                .collect(),
            None => Vec::new(),
        };
        // Another program taking the keys (a click on the taskbar, a window coming forward)
        // closes it; one of the overview's own windows doesn't.
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                return;
            }
            let session = Rc::clone(&this.session);
            // Looked at once the overview's windows are all open and known.
            cx.defer(move |cx| {
                let front = shell_desk::foreground();
                if front.is_some_and(|f| session.borrow().mine.contains(&f)) {
                    return;
                }
                close(&session, None, cx);
            });
        })
        .detach();
        let this = Self {
            session,
            me,
            origin,
            tiles,
            previews,
            picture,
            opened: Instant::now(),
            flown: None,
            lit: None,
            pointer_from: None,
            pointer_moved: false,
            empty,
            focus: cx.focus_handle(),
        };
        // The first frame: every picture exactly over its window.
        this.show_pictures(Phase::Opening(0.));
        this
    }

    fn phase(&self) -> Phase {
        let animate = crate::motion::enabled();
        let session = self.session.borrow();
        if let Some((at, chosen)) = session.closing {
            let t = if animate {
                at.elapsed().as_secs_f32() / BACK.as_secs_f32()
            } else {
                1.
            };
            return if t >= 1. {
                Phase::Closed
            } else {
                Phase::Closing(t, chosen)
            };
        }
        let t = if animate {
            self.opened.elapsed().as_secs_f32() / FLY.as_secs_f32()
        } else {
            1.
        };
        if t >= 1. {
            Phase::Open
        } else {
            Phase::Opening(t)
        }
    }

    /// Each picture's place now.
    fn frames_now(&self) -> Vec<Rect> {
        let phase = self.phase();
        (0..self.tiles.len())
            .map(|ix| self.frame(ix, phase).0)
            .collect()
    }

    /// Tile `ix`'s picture at `phase`: its place and opacity.
    fn frame(&self, ix: usize, phase: Phase) -> (Rect, u8) {
        let tile = &self.tiles[ix];
        match phase {
            Phase::Opening(t) => {
                let opacity = if tile.minimized { t / 0.35 } else { 1. };
                (
                    lerp(tile.home, tile.spot, crate::motion::spring_soft(t)),
                    to_byte(opacity),
                )
            }
            Phase::Open => (tile.spot, u8::MAX),
            Phase::Closing(t, chosen) => {
                let from = self
                    .flown
                    .as_ref()
                    .and_then(|f| f.get(ix).copied())
                    .unwrap_or(tile.spot);
                let chosen = chosen == Some(tile.window);
                // The chosen window comes back where it will be, minimized or not.
                let to = if chosen && tile.minimized {
                    tile.place.whole
                } else {
                    tile.home
                };
                let opacity = if tile.minimized && !chosen {
                    1. - (t - 0.55) / 0.45
                } else {
                    1.
                };
                (
                    lerp(from, to, crate::motion::spring_soft(t)),
                    to_byte(opacity),
                )
            }
            Phase::Closed => (tile.home, 0),
        }
    }

    /// Moves the pictures to where they are at `phase`.
    fn show_pictures(&self, phase: Phase) {
        for (ix, preview, part) in &self.previews {
            if phase == Phase::Closed {
                preview.show(None);
                continue;
            }
            let (place, opacity) = self.frame(*ix, phase);
            preview.show_part(Some(place), *part, opacity);
        }
    }

    /// How much of the wallpaper (and its dim) shows: it comes up as the pictures lift off and
    /// goes as they land.
    fn backdrop(phase: Phase) -> f32 {
        match phase {
            Phase::Opening(t) => crate::motion::ease_out_soft((t / 0.5).min(1.)),
            Phase::Open => 1.,
            Phase::Closing(t, _) => {
                1. - crate::motion::ease_out_soft(((t - 0.25) / 0.75).clamp(0., 1.))
            }
            Phase::Closed => 0.,
        }
    }

    /// How much the titles show: once the pictures are nearly there, and gone as they leave.
    fn titles(phase: Phase) -> f32 {
        match phase {
            Phase::Opening(t) => ((t - 0.6) / 0.4).clamp(0., 1.),
            Phase::Open => 1.,
            Phase::Closing(t, _) => (1. - t / 0.2).clamp(0., 1.),
            Phase::Closed => 0.,
        }
    }

    fn choose(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(window) = self.tiles.get(ix).map(|t| t.window) else {
            return;
        };
        let session = Rc::clone(&self.session);
        cx.defer(move |cx| close(&session, Some(window), cx));
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        let session = Rc::clone(&self.session);
        cx.defer(move |cx| close(&session, None, cx));
    }

    /// The wallpaper as the desktop draws it, on its color.
    fn wallpaper(&self, scale: f32) -> gpui::Div {
        let Some(picture) = self.picture.as_ref() else {
            // Prostor's desktop isn't drawing (it is off): the windows on black.
            return div().absolute().size_full().bg(theme::video_stage());
        };
        {
            let (r, g, b) = picture.wallpaper.background;
            let color = rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
            let pictures = crate::desk::wallpaper::Placed {
                wallpaper: &picture.wallpaper,
                natural: &picture.natural,
                scaled: &picture.scaled,
                origin: self.origin,
                scale,
            }
            .elements();
            div().absolute().size_full().bg(color).children(pictures)
        }
    }

    /// The ring around the lit picture, once the pictures have landed.
    fn ring(&self, settled: bool, scale: f32) -> Option<gpui::Div> {
        let at = |v: i32| px(v as f32 / scale);
        let ring = theme::scaled_px(RING);
        let (l, t, r, b) = self.tiles.get(self.lit.filter(|_| settled)?)?.spot;
        Some(
            div()
                .absolute()
                .left(at(l) - ring)
                .top(at(t) - ring)
                .w(at(r - l) + ring * 2.)
                .h(at(b - t) + ring * 2.)
                .rounded(theme::r_8())
                .bg(theme::overview_ring()),
        )
    }

    /// Each tile's title under its picture, and what takes the pointer there.
    fn tile_views(
        &self,
        titles: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        let at = |v: i32| px(v as f32 / scale);
        self.tiles
            .iter()
            .enumerate()
            .map(|(ix, tile)| {
                let (l, t, r, b) = tile.spot;
                let label = div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .max_w_full()
                    .px(theme::s_8())
                    .py(theme::s_4())
                    .rounded(theme::r_8())
                    .bg(theme::overview_plate())
                    .when_some(tile.icon.clone(), |row, icon| {
                        row.child(img(icon).size(theme::scaled_px(16.)).flex_none())
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(tile.title.clone()),
                    );
                div()
                    .id(("overview-tile", ix))
                    .absolute()
                    .left(at(l))
                    .top(at(t))
                    .w(at(r - l))
                    .h(at(b - t) + theme::scaled_px(LABEL))
                    .flex()
                    .flex_col()
                    .justify_end()
                    .items_center()
                    .child(label.opacity(titles))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered && this.pointer_moved {
                            this.lit = Some(ix);
                        } else if this.lit == Some(ix) {
                            this.lit = None;
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.choose(ix, cx);
                        }),
                    )
            })
            .collect()
    }

    /// The pointer over the overview: once it has really moved, the picture under it is lit.
    fn pointer_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = *self.pointer_from.get_or_insert(event.position);
        if !self.pointer_moved {
            let (dx, dy) = (
                f32::from(event.position.x - from.x),
                f32::from(event.position.y - from.y),
            );
            if dx.hypot(dy) < 4. {
                return;
            }
            self.pointer_moved = true;
        }
        let scale = window.scale_factor();
        let (x, y) = (
            f32::from(event.position.x) * scale,
            f32::from(event.position.y) * scale,
        );
        let under = self.tiles.iter().position(|t| {
            let (l, top, r, b) = t.spot;
            (l as f32..r as f32).contains(&x) && (top as f32..b as f32).contains(&y)
        });
        if under.is_some() && under != self.lit {
            self.lit = under;
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        let direction = match keys.key.as_str() {
            "escape" => return self.leave(cx),
            "enter" | "space" => {
                match self.lit {
                    Some(ix) => self.choose(ix, cx),
                    None => self.leave(cx),
                }
                return;
            }
            "tab" if keys.modifiers.shift => Step::Back,
            "tab" => Step::Next,
            "left" => Step::Left,
            "right" => Step::Right,
            "up" => Step::Up,
            "down" => Step::Down,
            _ => return,
        };
        let spots: Vec<Rect> = self.tiles.iter().map(|t| t.spot).collect();
        self.lit = step(&spots, self.lit, direction);
        cx.notify();
    }
}

/// A move of the keyboard's choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Next,
    Back,
    Left,
    Right,
    Up,
    Down,
}

/// The tile chosen after `step` from `from` (none yet: the first, or the last going back).
fn step(spots: &[Rect], from: Option<usize>, step: Step) -> Option<usize> {
    let count = spots.len();
    if count == 0 {
        return None;
    }
    // Reading order: by rows, then left to right.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&i| (spots[i].1, spots[i].0));
    let Some(from) = from else {
        return Some(if step == Step::Back {
            order[count - 1]
        } else {
            order[0]
        });
    };
    let at = order.iter().position(|&i| i == from).unwrap_or(0);
    let centre = |r: Rect| (i32::midpoint(r.0, r.2), i32::midpoint(r.1, r.3));
    let (x, y) = centre(spots[from]);
    match step {
        Step::Next => Some(order[(at + 1) % count]),
        Step::Back => Some(order[(at + count - 1) % count]),
        _ => {
            // The nearest in that direction, the straight line counting more than the side.
            let best = (0..count)
                .filter(|&i| i != from)
                .filter_map(|i| {
                    let (cx, cy) = centre(spots[i]);
                    let (along, aside) = match step {
                        Step::Left => (x - cx, cy - y),
                        Step::Right => (cx - x, cy - y),
                        Step::Up => (y - cy, cx - x),
                        _ => (cy - y, cx - x),
                    };
                    (along > 0).then(|| (i64::from(along) + 2 * i64::from(aside.abs()), i))
                })
                .min();
            Some(best.map_or(from, |(_, i)| i))
        }
    }
}

impl Render for Overview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let phase = self.phase();
        self.show_pictures(phase);
        match phase {
            Phase::Opening(_) | Phase::Closing(..) => window.request_animation_frame(),
            Phase::Closed => {
                cx.defer_in(window, |_, window, _| window.remove_window());
            }
            Phase::Open => {}
        }
        let scale = window.scale_factor();
        let backdrop = Self::backdrop(phase);
        let titles = Self::titles(phase);
        let settled = phase == Phase::Open;
        let background = self.wallpaper(scale);
        let lit = self.ring(settled, scale);
        let spots = self.tile_views(titles, scale, cx);
        div()
            .id("overview")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.leave(cx)),
            )
            .on_mouse_move(cx.listener(Self::pointer_moved))
            .size_full()
            .relative()
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::overview_ink())
            .child(
                div()
                    .absolute()
                    .size_full()
                    .opacity(backdrop)
                    .child(background)
                    .child(div().absolute().size_full().bg(theme::overview_dim())),
            )
            .children(lit)
            .children(spots)
            .when(self.empty, |root| {
                root.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(theme::fs_20())
                        .opacity(titles)
                        .child(t!("taskbar.overview_empty").to_string()),
                )
            })
    }
}

/// The tiles of `windows` on `screen`: where each is, in the overview's pixels, and its place
/// in the grid.
fn lay_out(screen: &Screen, windows: &[Found]) -> Vec<Tile> {
    let origin = (screen.whole.0, screen.whole.1);
    let local = |r: Rect| {
        (
            r.0 - origin.0,
            r.1 - origin.1,
            r.2 - origin.0,
            r.3 - origin.1,
        )
    };
    let scale = screen.scale;
    let at = |v: f32| (v * scale).round() as i32;
    let (wl, wt, wr, wb) = local(screen.work);
    let area = (
        wl + at(MARGIN),
        wt + at(MARGIN),
        wr - at(MARGIN),
        wb - at(MARGIN) + at(LABEL),
    );
    let items: Vec<Item> = windows
        .iter()
        .map(|(.., place)| {
            // A window's picture is the part of it that shows; a minimized one's all of it.
            let (l, t, r, b) = if place.minimized.is_some() {
                place.whole
            } else {
                place.visible
            };
            let (vl, vt, vr, vb) = place.visible;
            (
                (r - l, b - t),
                (i32::midpoint(vl, vr), i32::midpoint(vt, vb)),
            )
        })
        .collect();
    let spots = grid(&items, area, at(GAP), at(LABEL));
    let tiles: Vec<Tile> = windows
        .iter()
        .zip(spots)
        .map(|((window, title, icon, place), spot)| {
            let place = WindowPlace {
                whole: local(place.whole),
                visible: local(place.visible),
                minimized: place.minimized.map(|b| b.map(local)),
            };
            let size = (place.whole.2 - place.whole.0, place.whole.3 - place.whole.1);
            let home = match place.minimized {
                None => place.visible,
                Some(Some(button)) => shell_desk::fit_preview(size, button),
                // No button of Prostor's: from the bottom of the screen, small.
                Some(None) => {
                    let (x, y) = (i32::midpoint(wl, wr), wb);
                    shell_desk::fit_preview(size, (x - at(24.), y - at(32.), x + at(24.), y))
                }
            };
            Tile {
                window: *window,
                title: title.clone(),
                icon: icon.clone(),
                place,
                home,
                spot,
                minimized: place.minimized.is_some(),
            }
        })
        .collect();
    tiles
}

/// The part of a window that shows (without its invisible resize border), from its corner, in
/// the units DWM gives its size in (`source`): the window's own pixels, which differ from the
/// screen's for a program Windows scales.
fn shown_part(place: &WindowPlace, source: Option<(i32, i32)>) -> Option<Rect> {
    let (wl, wt, wr, wb) = place.whole;
    let (vl, vt, vr, vb) = place.visible;
    if place.visible == place.whole || wr <= wl || wb <= wt {
        return None;
    }
    let (sw, sh) = source.unwrap_or((wr - wl, wb - wt));
    let x = |v: i32| ((v - wl) as f32 * sw as f32 / (wr - wl) as f32).round() as i32;
    let y = |v: i32| ((v - wt) as f32 * sh as f32 / (wb - wt) as f32).round() as i32;
    Some((x(vl), y(vt), x(vr), y(vb)))
}

/// The way from `a` to `b` at `p` (it may pass 1 a little: a spring).
fn lerp(a: Rect, b: Rect, p: f32) -> Rect {
    let one = |from: i32, to: i32| from + ((to - from) as f32 * p).round() as i32;
    (one(a.0, b.0), one(a.1, b.1), one(a.2, b.2), one(a.3, b.3))
}

/// A count of windows as pixels count.
fn whole(count: usize) -> i32 {
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// An opacity of `0..1` as DWM takes it.
fn to_byte(opacity: f32) -> u8 {
    (opacity.clamp(0., 1.) * 255.).round() as u8
}

/// The grid: `items` (each window's size and the centre of where it is) laid in rows in `area`,
/// all shrunk alike, as much as the widest row or the rows' height together need, never past
/// [`MOST`] of their size; each row and the rows together centred, `label` left under each row
/// for the titles. The rows take the windows top to bottom and each row left to right, as they
/// stand on the screen, so each picture moves as little as it can. In the order of `items`.
fn grid(items: &[Item], area: Rect, gap: i32, label: i32) -> Vec<Rect> {
    let count = items.len();
    let mut spots = vec![(0, 0, 0, 0); count];
    if count == 0 {
        return spots;
    }
    let (room_w, room_h) = (
        (area.2 - area.0).max(1) as f32,
        (area.3 - area.1).max(1) as f32,
    );
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&i| (items[i].1.1, items[i].1.0));
    let mut best: Option<(f32, Vec<Vec<usize>>)> = None;
    for rows in 1..=count {
        let (per, extra) = (count / rows, count % rows);
        let mut taken = 0;
        let chunks: Vec<Vec<usize>> = (0..rows)
            .map(|row| {
                let len = per + usize::from(row < extra);
                let mut chunk = order[taken..taken + len].to_vec();
                taken += len;
                chunk.sort_by_key(|&i| items[i].1.0);
                chunk
            })
            .collect();
        let tall: f32 = chunks
            .iter()
            .map(|c| c.iter().map(|&i| items[i].0.1).max().unwrap_or(1) as f32)
            .sum();
        let between = (gap * (whole(rows) - 1) + label * whole(rows)) as f32;
        let mut scale = (room_h - between) / tall.max(1.);
        for chunk in &chunks {
            let wide: f32 = chunk.iter().map(|&i| items[i].0.0 as f32).sum();
            let room = room_w - (gap * (whole(chunk.len()) - 1)) as f32;
            scale = scale.min(room / wide.max(1.));
        }
        let scale = scale.clamp(0.02, MOST);
        if best.as_ref().is_none_or(|(b, _)| scale > *b + 0.001) {
            best = Some((scale, chunks));
        }
    }
    let Some((scale, chunks)) = best else {
        return spots;
    };
    let sized = |i: usize| {
        let (w, h) = items[i].0;
        (
            (w as f32 * scale).round() as i32,
            (h as f32 * scale).round() as i32,
        )
    };
    let heights: Vec<i32> = chunks
        .iter()
        .map(|c| c.iter().map(|&i| sized(i).1).max().unwrap_or(0))
        .collect();
    let total =
        heights.iter().sum::<i32>() + gap * (whole(chunks.len()) - 1) + label * whole(chunks.len());
    let mut y = area.1 + (area.3 - area.1 - total) / 2;
    for (chunk, height) in chunks.iter().zip(heights) {
        let width = chunk.iter().map(|&i| sized(i).0).sum::<i32>() + gap * (whole(chunk.len()) - 1);
        let mut x = area.0 + (area.2 - area.0 - width) / 2;
        for &i in chunk {
            let (w, h) = sized(i);
            let top = y + (height - h) / 2;
            spots[i] = (x, top, x + w, top + h);
            x += w + gap;
        }
        y += height + label + gap;
    }
    spots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_window_shrinks_a_little_in_the_middle() {
        let spots = grid(&[((1000, 800), (500, 400))], (0, 0, 2000, 1200), 20, 30);
        let (l, t, r, b) = spots[0];
        assert_eq!((r - l, b - t), (880, 704));
        // Centred, the title's room under it counted.
        assert_eq!(l, 560);
        assert_eq!(t + (b - t) + 30 + t, 1200);
    }

    #[test]
    fn windows_keep_their_order_on_the_screen() {
        // Four alike, two above two: two rows of two, each where it stood.
        let size = (800, 600);
        let items = [
            (size, (1500, 900)),
            (size, (300, 200)),
            (size, (1500, 200)),
            (size, (300, 900)),
        ];
        let spots = grid(&items, (0, 0, 1920, 1080), 20, 30);
        let centre = |r: Rect| (i32::midpoint(r.0, r.2), i32::midpoint(r.1, r.3));
        let (top_left, top_right) = (centre(spots[1]), centre(spots[2]));
        let (bottom_left, bottom_right) = (centre(spots[3]), centre(spots[0]));
        assert!(top_left.0 < top_right.0 && top_left.1 == top_right.1);
        assert!(bottom_left.0 < bottom_right.0 && bottom_left.1 > top_left.1);
        // No two overlap, all inside.
        for (i, a) in spots.iter().enumerate() {
            assert!(a.0 >= 0 && a.1 >= 0 && a.2 <= 1920 && a.3 <= 1080);
            for b in &spots[i + 1..] {
                assert!(a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1);
            }
        }
    }

    #[test]
    fn many_windows_take_rows() {
        let items: Vec<_> = (0..9).map(|i| ((1600, 1000), (i * 10, 0))).collect();
        let spots = grid(&items, (0, 0, 1920, 1080), 20, 30);
        let mut rows: Vec<i32> = spots.iter().map(|s| s.1).collect();
        rows.dedup();
        rows.sort_unstable();
        rows.dedup();
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn the_arrows_go_to_the_nearest_that_way() {
        // Two rows: 0 1 2 over 3 4.
        let spots = [
            (0, 0, 100, 100),
            (200, 0, 300, 100),
            (400, 0, 500, 100),
            (100, 200, 200, 300),
            (300, 200, 400, 300),
        ];
        assert_eq!(step(&spots, None, Step::Next), Some(0));
        assert_eq!(step(&spots, None, Step::Back), Some(4));
        assert_eq!(step(&spots, Some(0), Step::Right), Some(1));
        assert_eq!(step(&spots, Some(2), Step::Right), Some(2));
        assert_eq!(step(&spots, Some(4), Step::Up), Some(1));
        assert_eq!(step(&spots, Some(0), Step::Down), Some(3));
        assert_eq!(step(&spots, Some(2), Step::Next), Some(3));
        assert_eq!(step(&spots, Some(0), Step::Back), Some(4));
    }

    #[test]
    fn the_part_that_shows_is_cut_from_the_picture() {
        // Windows 10: 7 px of invisible border left, right and below.
        let place = WindowPlace {
            whole: (100, 100, 914, 707),
            visible: (107, 100, 907, 700),
            minimized: None,
        };
        assert_eq!(shown_part(&place, None), Some((7, 0, 807, 600)));
        // A program Windows scales (150 %): DWM gives its size in its own pixels.
        assert_eq!(shown_part(&place, Some((543, 405))), Some((5, 0, 538, 400)));
        let plain = WindowPlace {
            visible: place.whole,
            ..place
        };
        assert_eq!(shown_part(&plain, None), None);
    }
}
