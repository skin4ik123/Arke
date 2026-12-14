//! The file operations' window, as Windows' copy dialog: each running copy, move or delete with
//! what it does, a bar, how far and how fast it is and the time left, and Cancel. It opens a
//! moment after a job starts (a quick copy shows none) and closes once none runs; closed by hand,
//! it stays closed until another job starts. The jobs are the operation center's
//! (`op_center.rs`); the ring in the top bar still lists them all.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, App, AppContext as _, Context, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, div, px, relative, size,
};

use rust_i18n::t;

use crate::op_center::{Job, OpCenter, op_icon};
use crate::theme::{self, UiFont as _};

/// How long a job runs before the window opens for it.
const SHOW_AFTER: Duration = Duration::from_millis(1000);

/// How often the jobs are looked at, and the window drawn again while it is open.
const TICK: Duration = Duration::from_millis(250);

/// The window's width and the height of one job (its client area: Windows adds the title bar).
const WIDTH: f32 = 460.;
const JOB_H: f32 = 92.;

/// The most jobs the window grows to show; more scroll.
const MOST_SHOWN: usize = 4;

/// The window while it is open, and the jobs it was closed by hand on.
#[derive(Default)]
struct State {
    open: Option<WindowHandle<OpWindow>>,
    /// Jobs running when the window was closed by hand: they don't open it again.
    dismissed: HashSet<u64>,
    /// How many jobs the window was sized for.
    sized_for: usize,
}

impl Global for State {}

/// Opens and closes the window as jobs come and go, for as long as the app runs.
pub(crate) fn follow(cx: &mut App) {
    cx.set_global(State::default());
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            cx.update(look);
        }
    })
    .detach();
}

/// Whether the window is wanted: a job runs, has run [`SHOW_AFTER`], and wasn't running when the
/// window was closed by hand.
fn wanted(jobs: &[Job], dismissed: &HashSet<u64>, now: Instant) -> bool {
    jobs.iter().any(|job| {
        job.running()
            && !job.queued()
            && !asking(job)
            && !dismissed.contains(&job.id)
            && now.duration_since(job.started) >= SHOW_AFTER
    })
}

/// Whether `job` waits for the user's choices about names taken where it goes: the explorer's
/// dialog asks, and the window would cover it (Artur, 14.12).
fn asking(job: &Job) -> bool {
    job.progress.asking.load(Ordering::Relaxed)
}

/// Whether the window is open: the explorer's own progress card gives way to it, one progress at a
/// time (Artur saw two).
pub(crate) fn is_open(cx: &App) -> bool {
    cx.try_global::<State>()
        .is_some_and(|state| state.open.is_some())
}

/// The jobs the window shows: those running, queued ones too.
fn shown(jobs: &[Job]) -> usize {
    jobs.iter().filter(|job| job.running()).count()
}

fn look(cx: &mut App) {
    let jobs = OpCenter::jobs(cx);
    let running: HashSet<u64> = jobs.iter().filter(|j| j.running()).map(|j| j.id).collect();
    // Every running job waits for the user's choices: the window goes until one goes on.
    let all_asking = jobs.iter().filter(|j| j.running()).all(asking);
    let want = wanted(jobs, &cx.global::<State>().dismissed, Instant::now());
    let count = shown(jobs).clamp(1, MOST_SHOWN);
    let state = cx.global_mut::<State>();
    // Jobs that ended don't keep the window closed for the next ones.
    state.dismissed.retain(|id| running.contains(id));
    match state.open {
        Some(handle) if running.is_empty() || all_asking => {
            state.open = None;
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        Some(handle) => {
            let resize = state.sized_for != count;
            state.sized_for = count;
            let alive = handle
                .update(cx, |this, window, cx| {
                    if resize {
                        window.resize(size(px(WIDTH), px(height(count))));
                    }
                    let title = OpWindow::title(cx);
                    if title != this.title {
                        window.set_window_title(&title);
                        this.title = title;
                    }
                    cx.notify();
                })
                .is_ok();
            if !alive {
                cx.global_mut::<State>().open = None;
            }
        }
        None if want => open(count, cx),
        None => {}
    }
}

/// The window's height for `count` jobs.
fn height(count: usize) -> f32 {
    JOB_H * count as f32
}

fn open(count: usize, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
            None,
            size(px(WIDTH), px(height(count))),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(t!("opwin.title").into_owned().into()),
            ..Default::default()
        }),
        // It doesn't take the keyboard from what is being typed in.
        focus: false,
        show: true,
        is_resizable: false,
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        #[cfg(windows)]
        if let Some(hwnd) = crate::shell::window_ref(window) {
            crate::platform::sys::label_app_window(hwnd);
        }
        cx.new(|cx| {
            // Closed by hand: the jobs running now don't open it again.
            window.on_window_should_close(cx, |_, cx| {
                let running: Vec<u64> = OpCenter::jobs(cx)
                    .iter()
                    .filter(|j| j.running())
                    .map(|j| j.id)
                    .collect();
                let state = cx.global_mut::<State>();
                state.dismissed.extend(running);
                state.open = None;
                true
            });
            OpWindow {
                title: String::new(),
                bars: HashMap::new(),
                last_frame: Instant::now(),
            }
        })
    });
    match opened {
        Ok(handle) => {
            let state = cx.global_mut::<State>();
            state.open = Some(handle);
            state.sized_for = count;
        }
        Err(err) => log::warn!("operations: the window didn't open: {err}"),
    }
}

/// The window's view: it draws the operation center's running jobs.
pub(crate) struct OpWindow {
    /// The title set last ("42% complete").
    title: String,
    /// How full each job's bar is drawn: it glides to the job's progress rather than jumping
    /// at each look.
    bars: HashMap<u64, f32>,
    /// When the last frame was drawn, for the glide.
    last_frame: Instant,
}

/// How quickly a bar glides to its job's progress: the share of the way left covered per second
/// is `1 - e^-GLIDE`.
const GLIDE: f32 = 8.;

/// One run of the moving segment of a bar whose job doesn't know its size yet.
const BUSY_RUN: Duration = Duration::from_millis(1400);

impl OpWindow {
    /// "42% complete" for the first job that knows how far it is, else "File operations".
    fn title(cx: &App) -> String {
        OpCenter::jobs(cx)
            .iter()
            .filter(|job| job.running())
            .find_map(Job::fraction)
            .map_or_else(
                || t!("opwin.title").into_owned(),
                |f| {
                    let percent = ((f * 100.).floor() as u32).min(99);
                    t!("opwin.complete", percent = percent).into_owned()
                },
            )
    }

    /// A job's bar, `full` of the way; without, how much is left isn't known yet, and a segment
    /// runs along it, as in Windows.
    fn bar(id: u64, full: Option<f32>) -> gpui::Div {
        let track = div()
            .relative()
            .w_full()
            .h(theme::s_6())
            .rounded(theme::r_4())
            .bg(theme::wash())
            .overflow_hidden();
        if let Some(full) = full {
            return track.child(
                div()
                    .h_full()
                    .rounded(theme::r_4())
                    .bg(theme::signal())
                    .w(relative(full)),
            );
        }
        let segment = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(relative(0.3))
            .rounded(theme::r_4())
            .bg(theme::signal());
        if crate::motion::enabled() {
            track.child(
                segment.with_animation(
                    ("op-window-busy", id),
                    Animation::new(BUSY_RUN)
                        .repeat()
                        .with_easing(gpui::ease_in_out),
                    |el, t| el.left(relative(1.3f32.mul_add(t, -0.3))),
                ),
            )
        } else {
            track.child(segment.left(relative(0.35)))
        }
    }

    /// One job: its icon and what it does, the bar, how far and how fast, and Cancel.
    fn job(ix: usize, job: &Job, bar: Option<f32>) -> gpui::AnyElement {
        let stopping = job.progress.cancel.load(Ordering::Relaxed);
        let progress = Arc::clone(&job.progress);
        let id = job.id;
        let bar = Self::bar(id, bar);
        let card = div()
            .id(("op-window-job", ix))
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .px(theme::s_16())
            .py(theme::s_12())
            .h(px(JOB_H))
            .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        gpui::svg()
                            .path(op_icon(job.verb).path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(theme::FW_STRONG)
                            .child(job.title_parts().text()),
                    ),
            )
            .child(bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(job.detail()),
                    )
                    .child(
                        crate::components::Button::new(
                            ("op-window-cancel", ix),
                            t!("toast.cancel").into_owned(),
                        )
                        .variant(crate::components::ButtonVariant::Subtle)
                        .disabled(stopping)
                        .into_div()
                        .flex_none()
                        .when(!stopping, |d| {
                            d.on_click(move |_, _, _| {
                                progress.cancel.store(true, Ordering::Relaxed);
                                // A queued job leaves the line right away; the window shows
                                // the job stopping at its next look.
                                crate::op_queue::wake();
                            })
                        }),
                    ),
            );
        // A job's card comes in once, when it starts showing.
        crate::motion::appear(card, ("op-window-in", id), 0., crate::motion::NUDGE)
    }
}

impl Render for OpWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        let animate = crate::motion::enabled();
        let step = 1. - (-GLIDE * elapsed).exp();
        let mut gliding = false;
        let running: Vec<&Job> = OpCenter::jobs(cx).iter().filter(|j| j.running()).collect();
        self.bars
            .retain(|id, _| running.iter().any(|j| j.id == *id));
        let jobs: Vec<gpui::AnyElement> = running
            .iter()
            .enumerate()
            .map(|(ix, job)| {
                let bar = job.fraction().map(|target| {
                    let shown = self.bars.entry(job.id).or_insert(0.);
                    if animate && (target - *shown).abs() > 0.002 {
                        *shown += (target - *shown) * step;
                        gliding = true;
                    } else {
                        *shown = target;
                    }
                    *shown
                });
                Self::job(ix, job, bar)
            })
            .collect();
        if gliding {
            crate::motion::note_frame();
            window.request_animation_frame();
        }
        div()
            .id("op-window")
            .size_full()
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            // Solid: the window has Windows' own frame and no Mica behind it, so Windows 11's
            // paper, a veil meant to lie over Mica, showed the white under it through (washed out
            // grey text on light lilac in the dark theme).
            .bg(theme::surface())
            .overflow_y_scroll()
            .children(jobs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quick job shows no window; one that runs a while does, unless the window was closed on
    /// it, and a queued one doesn't open it.
    #[test]
    fn the_window_opens_for_jobs_that_take_a_while() {
        let now = Instant::now();
        let job = |id: u64, ago: u64, queued: bool| {
            let job = crate::op_center::test_job(id, now.checked_sub(Duration::from_millis(ago)));
            job.progress.queued.store(queued, Ordering::Relaxed);
            job
        };
        let none = HashSet::new();
        assert!(!wanted(&[job(1, 300, false)], &none, now), "a quick one");
        assert!(
            wanted(&[job(1, 1500, false)], &none, now),
            "one that takes a while"
        );
        assert!(
            !wanted(&[job(1, 1500, true)], &none, now),
            "one waiting its turn"
        );
        let closed: HashSet<u64> = [1].into();
        assert!(
            !wanted(&[job(1, 1500, false)], &closed, now),
            "closed on it"
        );
        assert!(
            wanted(&[job(1, 1500, false), job(2, 1200, false)], &closed, now),
            "another job opens it again"
        );
        let asking = job(3, 1500, false);
        asking.progress.asking.store(true, Ordering::Relaxed);
        assert!(
            !wanted(&[asking], &none, now),
            "one waiting for the user's choices: the dialog asking isn't covered"
        );
    }
}
