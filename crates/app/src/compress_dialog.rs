//! "Compress…": an archive with every setting (`docs/fork/ARCHIVES.md`): its name, the format
//! (ZIP, 7z, TAR and the compressed tars), how hard to compress, the method, a password (zip and
//! 7z, AES-256; 7z can hide the names too) and volumes to split it into (zip and 7z).
//!
//! The password lives only in this dialog's inputs and the job it starts: never logged, never
//! saved. It is typed twice, as a mistyped one would lock the files away for good.

use arke_core::archive::create::{Format, Level, MIN_VOLUME, Method, Settings};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    SharedString, Subscription, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::net_dialog::{field, label};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(compress_dialog, [CompressCancel]);

const CONTEXT: &str = "CompressDialog";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CompressCancel, Some(CONTEXT))]);
}

/// The sizes offered to split an archive into: none, then what fits a mail, a CD, a DVD and a
/// FAT32 flash drive.
const VOLUMES: [Option<u64>; 5] = [
    None,
    Some(25 * 1024 * 1024),
    Some(700 * 1024 * 1024),
    Some(4_480 * 1024 * 1024),
    Some(4_095 * 1024 * 1024),
];

/// The formats offered first (the tars behind TAR).
const MAIN: [Format; 3] = [Format::Zip, Format::SevenZip, Format::Tar];

/// The tars' compressions, after TAR.
const TARS: [Format; 5] = [
    Format::Tar,
    Format::TarGz,
    Format::TarXz,
    Format::TarBz2,
    Format::TarZst,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompressEvent {
    /// Make the archive `name` (its extension added) with these settings.
    Submit { name: String, settings: Settings },
    /// Cancelled or closed.
    Closed,
}

pub(crate) struct CompressDialog {
    format: Format,
    level: Level,
    /// The method for zip and 7z; `None`: the format's usual one.
    method: Option<Method>,
    hide_names: bool,
    /// Which of [`VOLUMES`].
    volume: usize,
    /// What is wrong with the password, said under it.
    problem: Option<SharedString>,
    /// Cancelled, and fading out until the window drops it.
    leaving: bool,
    focus: FocusHandle,
    /// The rows of choices, each a Tab stop whose choice the arrows move.
    rows: [FocusHandle; 5],
    name: Entity<TextInput>,
    password: Entity<TextInput>,
    again: Entity<TextInput>,
    _inputs: Vec<Subscription>,
}

impl EventEmitter<CompressEvent> for CompressDialog {}

impl Focusable for CompressDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CompressDialog {
    /// For an archive named `stem` (without its extension).
    pub(crate) fn new(stem: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(stem, cx).key_stop());
        let masked = |cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new("", cx).key_stop();
                input.set_masked(true, cx);
                input
            })
        };
        let password = masked(cx);
        let again = masked(cx);
        let inputs = [&name, &password, &again]
            .into_iter()
            .map(|input| cx.subscribe_in(input, window, Self::on_input))
            .collect();
        window.focus(&name.focus_handle(cx), cx);
        Self {
            format: Format::Zip,
            level: Level::Normal,
            method: None,
            hide_names: false,
            volume: 0,
            problem: None,
            leaving: false,
            focus: cx.focus_handle(),
            rows: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
            name,
            password,
            again,
            _inputs: inputs,
        }
    }

    /// Enter makes the archive and Esc cancels in any field; typing clears what was said.
    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.submit(window, cx),
            InputEvent::Cancel => self.cancel(cx),
            InputEvent::Changed => {
                if self.problem.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).text().trim().to_owned();
        if name.is_empty() || arke_core::path::validate_file_name(&name).is_err() {
            window.focus(&self.name.focus_handle(cx), cx);
            return;
        }
        let password = self.password.read(cx).text().to_owned();
        let again = self.again.read(cx).text().to_owned();
        if self.format.takes_password() && password != again {
            self.problem = Some(t!("compress.passwords_differ").into());
            self.again.update(cx, |input, cx| input.set_text("", cx));
            window.focus(&self.again.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        let password = (self.format.takes_password() && !password.is_empty()).then_some(password);
        let settings = Settings {
            format: self.format,
            level: self.level,
            method: self.method,
            hide_names: self.hide_names && password.is_some(),
            password,
            volume: VOLUMES[self.volume].filter(|_| self.format.splits()),
        };
        self.clear(cx);
        cx.emit(CompressEvent::Submit { name, settings });
    }

    fn clear(&self, cx: &mut Context<Self>) {
        for input in [&self.password, &self.again] {
            input.update(cx, |input, cx| input.set_text("", cx));
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        self.clear(cx);
        self.leaving = true;
        cx.emit(CompressEvent::Closed);
    }

    fn set_format(&mut self, format: Format, cx: &mut Context<Self>) {
        if self.format != format {
            self.format = format;
            self.method = None;
            cx.notify();
        }
    }

    /// One row of choices, the chosen one lit.
    fn choices<T: Copy + PartialEq + 'static>(
        id: &'static str,
        title: SharedString,
        options: &[(T, SharedString)],
        chosen: T,
        pick: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static,
        row: &FocusHandle,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let values: Vec<T> = options.iter().map(|(v, _)| *v).collect();
        let at = values.iter().position(|v| *v == chosen).unwrap_or(0);
        crate::components::Segmented::new()
            .into_div()
            .id(id)
            // A screen reader names the row by its title and reads its choices as radio buttons.
            .a11y(gpui::Role::RadioGroup, title)
            .track_focus(row)
            // Left and Right move the choice, as in a group of radio buttons.
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                let to = match event.keystroke.key.as_str() {
                    "left" | "up" => at.checked_sub(1),
                    "right" | "down" => Some(at + 1).filter(|n| *n < values.len()),
                    _ => return,
                };
                if let Some(to) = to {
                    pick(this, values[to], cx);
                }
                cx.stop_propagation();
            }))
            .when(row.is_focused(window), |d| {
                d.shadow(theme::focus_ring())
            })
            .flex_none()
            .flex_wrap()
            .items_center()
            .children(options.iter().enumerate().map(|(ix, (value, text))| {
                let value = *value;
                let on = value == chosen;
                div()
                    .id((id, ix))
                    // A screen reader names it and says which is chosen.
                    .a11y(gpui::Role::RadioButton, text.clone())
                    .aria_toggled(crate::a11y::toggled(on))
                    .h(theme::scaled_px(28.))
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .text_size(theme::fs_12())
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .child(text.clone())
                    .when(true, |d| {
                        crate::components::segment(d, on, theme::text_subtle())
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        pick(this, value, cx);
                    }))
            }))
    }

    fn row(title: impl Into<SharedString>, body: impl IntoElement) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(theme::s_4())
            .child(label(title.into()))
            .child(body)
    }
}

fn level_name(level: Level) -> SharedString {
    match level {
        Level::Store => t!("compress.level_store"),
        Level::Fastest => t!("compress.level_fastest"),
        Level::Fast => t!("compress.level_fast"),
        Level::Normal => t!("compress.level_normal"),
        Level::Maximum => t!("compress.level_max"),
        Level::Ultra => t!("compress.level_ultra"),
    }
    .into_owned()
    .into()
}

fn volume_name(volume: Option<u64>) -> SharedString {
    match volume {
        None => t!("compress.volume_none").into_owned().into(),
        Some(bytes) => {
            let mb = bytes / (1024 * 1024);
            if mb >= 1024 {
                format!("{:.1} {}", mb as f64 / 1024.0, t!("compress.gb")).into()
            } else {
                format!("{mb} {}", t!("compress.mb")).into()
            }
        }
    }
}

impl CompressDialog {
    /// The format, and the tar's compression once TAR is chosen.
    fn format_rows(&self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let format = self.format;
        let main = if TARS.contains(&format) {
            Format::Tar
        } else {
            format
        };
        let formats: Vec<(Format, SharedString)> =
            MAIN.iter().map(|f| (*f, f.label().into())).collect();
        let mut rows = vec![
            Self::row(
                t!("compress.format"),
                Self::choices(
                    "compress-format",
                    t!("compress.format").into_owned().into(),
                    &formats,
                    main,
                    Self::set_format,
                    &self.rows[0],
                    window,
                    cx,
                ),
            )
            .into_any_element(),
        ];
        if main == Format::Tar {
            let tars: Vec<(Format, SharedString)> = TARS
                .iter()
                .map(|f| {
                    let text = if *f == Format::Tar {
                        t!("compress.tar_plain").into_owned().into()
                    } else {
                        f.extension()
                            .trim_start_matches(".tar.")
                            .to_uppercase()
                            .into()
                    };
                    (*f, text)
                })
                .collect();
            rows.push(
                Self::row(
                    t!("compress.tar_with"),
                    Self::choices(
                        "compress-tar",
                        t!("compress.tar_with").into_owned().into(),
                        &tars,
                        format,
                        Self::set_format,
                        &self.rows[1],
                        window,
                        cx,
                    ),
                )
                .into_any_element(),
            );
        }
        rows
    }

    /// How hard to compress, and the method (zip and 7z, when compressing at all).
    fn compression_rows(&self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if self.format.has_levels() {
            let levels: Vec<(Level, SharedString)> =
                Level::ALL.iter().map(|l| (*l, level_name(*l))).collect();
            rows.push(
                Self::row(
                    t!("compress.level"),
                    Self::choices(
                        "compress-level",
                        t!("compress.level").into_owned().into(),
                        &levels,
                        self.level,
                        |this, l, cx| {
                            this.level = l;
                            cx.notify();
                        },
                        &self.rows[2],
                        window,
                        cx,
                    ),
                )
                .into_any_element(),
            );
        }
        let methods = self.format.methods();
        if !methods.is_empty() && self.level != Level::Store {
            let chosen = self.method.unwrap_or(methods[0]);
            let options: Vec<(Method, SharedString)> =
                methods.iter().map(|m| (*m, m.label().into())).collect();
            rows.push(
                Self::row(
                    t!("compress.method"),
                    Self::choices(
                        "compress-method",
                        t!("compress.method").into_owned().into(),
                        &options,
                        chosen,
                        |this, m, cx| {
                            this.method = Some(m);
                            cx.notify();
                        },
                        &self.rows[3],
                        window,
                        cx,
                    ),
                )
                .into_any_element(),
            );
        }
        rows
    }

    /// The password twice, hiding the names (7z), and what is wrong with them.
    fn protection_rows(&self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::components::{Checkbox, error_line};
        if !self.format.takes_password() {
            return Vec::new();
        }
        let mut rows = vec![
            div()
                .flex()
                .gap(theme::s_8())
                .child(div().flex_1().min_w_0().child(Self::row(
                    t!("compress.password"),
                    field(&self.password, window, cx),
                )))
                .child(div().flex_1().min_w_0().child(Self::row(
                    t!("compress.password_again"),
                    field(&self.again, window, cx),
                )))
                .into_any_element(),
        ];
        if self.format.hides_names() {
            let this = cx.entity().downgrade();
            rows.push(
                Checkbox::new(
                    "compress-hide-names",
                    t!("compress.hide_names").into_owned(),
                    self.hide_names,
                )
                .key_stop()
                .on_toggle(move |on, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.hide_names = on;
                        cx.notify();
                    });
                })
                .into_any_element(),
            );
        }
        if let Some(problem) = self.problem.clone() {
            rows.push(error_line(problem.to_string()).into_any_element());
        }
        rows
    }

    /// The volumes to split into (zip and 7z).
    fn split_row(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.format.splits() {
            return None;
        }
        let volumes: Vec<(usize, SharedString)> = VOLUMES
            .iter()
            .enumerate()
            .map(|(ix, v)| (ix, volume_name(*v)))
            .collect();
        Some(
            Self::row(
                t!("compress.split"),
                Self::choices(
                    "compress-volume",
                    t!("compress.split").into_owned().into(),
                    &volumes,
                    self.volume,
                    |this, v, cx| {
                        this.volume = v;
                        cx.notify();
                    },
                    &self.rows[4],
                    window,
                    cx,
                ),
            )
            .into_any_element(),
        )
    }
}

impl Render for CompressDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::components::{Button, Dialog, DialogButtons};
        let body = div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .min_w_0()
            .child(Self::row(
                t!("compress.name"),
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(field(&self.name, window, cx)),
                    )
                    .child(
                        div()
                            .text_color(theme::text_muted())
                            .child(self.format.extension()),
                    ),
            ))
            .children(self.format_rows(window, cx))
            .children(self.compression_rows(window, cx))
            .children(self.protection_rows(window, cx))
            .children(self.split_row(window, cx));
        Dialog::new("compress", t!("compress.title").into_owned())
            .width(crate::components::DialogWidth::Form)
            .leaving(self.leaving.then(|| "compress-leave".into()))
            .key_context(CONTEXT)
            .focus_scope(&self.focus)
            .on_action(cx.listener(|this, _: &CompressCancel, _, cx| this.cancel(cx)))
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.cancel(cx)))
            .child(body)
            .buttons(DialogButtons::new(
                Button::new("compress-cancel", t!("confirm.cancel").into_owned())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                Button::new("compress-ok", t!("compress.ok").into_owned()).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)),
                ),
            ))
    }
}

/// The smallest volume offered is far over the smallest made.
const _: () = assert!(25 * 1024 * 1024 > MIN_VOLUME);
