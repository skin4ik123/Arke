//! Arke's own desktop (`arke.exe --desk`, docs/fork/SHELL.md): a window laid into the shell's
//! desktop view, over its icon list, that draws the wallpaper and the desktop's icons where
//! Windows has them.
//!
//! It runs in a process of its own, so a desktop that stops can't take a file window with it.
//! Its window presents through DirectComposition like Arke's others: checked on Windows 10's and
//! 11's shells, a child of Explorer's desktop view shows it as a top-level window does.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, Context, ObjectFit, Pixels, QuitMode, Render, RenderImage, Rgba,
    Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, img, point,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;

use crate::assets::Assets;
use crate::platform::desk::{self as shell_desk, DeskItem, DeskLayout, Wallpaper, WallpaperFit};
use crate::platform::types::WindowRef;
use crate::theme;

/// The argument that starts the desktop.
pub(crate) const ARG: &str = "--desk";

/// The icons' size when the shell's view doesn't say (Windows' "Medium icons").
const MEDIUM_ICONS: i32 = 48;

/// The cell of an icon when the shell's view doesn't say: Windows' default spacing at 100 %.
const DEFAULT_CELL: (f32, f32) = (76., 76.);

/// The labels' font: the one Windows draws desktop labels in.
const LABEL_FONT: &str = "Segoe UI";

/// Where the shell draws an icon and its label relative to the item's position in its view, at
/// 100 %, measured against the shell's own desktop on Windows 10 and 11: the position is the
/// icon's left edge, the icon starts this far below it, and the label's line box starts this far
/// below the icon (its first line's ascent then lands where the shell's text does).
const ICON_TOP: f32 = 8.;
const LABEL_GAP: f32 = -1.;
/// The label's line height, as the shell's (12 px Segoe UI on a 16 px line).
const LABEL_LINE: f32 = 16.;

/// Starts Arke's desktop and runs it until it is closed.
pub(crate) fn run() -> std::process::ExitCode {
    crate::platform::sys::refresh_ui_settings();
    rust_i18n::set_locale(&crate::platform::sys::ui_locale());
    let Some(view) = shell_desk::desk_view() else {
        return std::process::ExitCode::FAILURE;
    };
    let app = application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| open(view, cx));
    std::process::ExitCode::SUCCESS
}

/// Opens the desktop's window and lays it into the shell's desktop view `view`.
fn open(view: WindowRef, cx: &mut App) {
    let (width, height) = shell_desk::client_size(view).unwrap_or((1280, 720));
    let options = WindowOptions {
        // Laid out again in the view's pixels once it is in the view (`embed`).
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width as f32), px(height as f32)),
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
    let opened = cx.open_window(options, move |window, cx| {
        let me = crate::shell::window_ref(window);
        if let Some(me) = me {
            shell_desk::embed(me, view);
        }
        let scale = window.scale_factor();
        cx.new(|cx| Desk::new(view, me, scale, cx))
    });
    if let Err(err) = opened {
        log::error!("desktop: the window didn't open: {err}");
        cx.quit();
    }
}

/// The desktop's window: wallpaper and icons.
struct Desk {
    /// The shell's desktop view this window lies in.
    view: WindowRef,
    layout: DeskLayout,
    wallpaper: Wallpaper,
    /// Each screen's picture size (physical pixels), for the placings that draw it at its own
    /// size (Center, Tile); in the order of `wallpaper.screens`.
    picture_sizes: Vec<Option<(u32, u32)>>,
    /// The icons, in the order of `layout.items`; `None` until read.
    icons: Vec<Option<Arc<RenderImage>>>,
    /// Where the view's client area starts on the virtual screen (physical pixels).
    origin: (i32, i32),
    /// `ARKE_DESK_DEBUG`: what the shell reported, drawn in a corner (for the screenshots the
    /// fork's checks take on Windows).
    diagnostics: bool,
}

impl Desk {
    fn new(view: WindowRef, me: Option<WindowRef>, scale: f32, cx: &mut Context<Self>) -> Self {
        let layout = shell_desk::layout().unwrap_or_default();
        let wallpaper = shell_desk::wallpaper().unwrap_or_default();
        let origin = shell_desk::client_origin(view).unwrap_or((0, 0));
        let this = Self {
            view,
            icons: vec![None; layout.items.len()],
            picture_sizes: vec![None; wallpaper.screens.len()],
            layout,
            wallpaper,
            origin,
            diagnostics: std::env::var_os("ARKE_DESK_DEBUG").is_some(),
        };
        this.read_icons(scale, cx);
        this.read_picture_sizes(cx);
        // GPUI may still place and show the window as a top-level one after building it; lay it
        // back into the view once that is done.
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            if let Some(me) = me {
                shell_desk::embed(me, view);
            }
        })
        .detach();
        this
    }

    /// The icons' side in logical pixels: the shell's view gives it at 100 %, as Windows' icon
    /// sizes are (Small 32, Medium 48, Large 96).
    fn icon_side(&self) -> f32 {
        let side = if self.layout.icon_size > 0 {
            self.layout.icon_size
        } else {
            MEDIUM_ICONS
        };
        side as f32
    }

    /// Reads every item's icon off the UI thread, at the size it is drawn at on this window's
    /// screen (`scale`: physical pixels per logical one).
    fn read_icons(&self, scale: f32, cx: &mut Context<Self>) {
        let scale = scale.max(1.);
        let side = (self.icon_side() * scale).round() as u32;
        let wanted: Vec<(usize, String)> = self
            .layout
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| (ix, item.parsing.clone()))
            .collect();
        let read = cx.background_executor().spawn(async move {
            wanted
                .into_iter()
                .map(|(ix, parsing)| {
                    let icon = shell_desk::file_icon(Path::new(&parsing), side)
                        .and_then(crate::media::to_render_image);
                    (ix, icon)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let icons = read.await;
            let _ = this.update(cx, |this, cx| {
                for (ix, icon) in icons {
                    if let Some(slot) = this.icons.get_mut(ix) {
                        *slot = icon;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the pictures' sizes off the UI thread, for Center and Tile.
    fn read_picture_sizes(&self, cx: &mut Context<Self>) {
        if !matches!(
            self.wallpaper.fit,
            WallpaperFit::Center | WallpaperFit::Tile
        ) {
            return;
        }
        let pictures: Vec<Option<PathBuf>> = self
            .wallpaper
            .screens
            .iter()
            .map(|s| s.picture.clone())
            .collect();
        let read = cx.background_executor().spawn(async move {
            pictures
                .into_iter()
                .map(|p| p.and_then(|p| image::image_dimensions(p).ok()))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let sizes = read.await;
            let _ = this.update(cx, |this, cx| {
                this.picture_sizes = sizes;
                cx.notify();
            });
        })
        .detach();
    }

    /// One screen's wallpaper, placed in this window (`scale`: physical pixels per logical one).
    fn screen_wallpaper(&self, ix: usize, scale: f32) -> Option<AnyElement> {
        let screen = self.wallpaper.screens.get(ix)?;
        let (left, top, width, height) = screen.rect;
        let at = |v: i32| px(v as f32 / scale);
        let frame = div()
            .absolute()
            .left(at(left - self.origin.0))
            .top(at(top - self.origin.1))
            .w(at(width))
            .h(at(height))
            .overflow_hidden();
        let picture = screen.picture.clone()?;
        let natural = self.picture_sizes.get(ix).copied().flatten();
        Some(match self.wallpaper.fit {
            WallpaperFit::Fill | WallpaperFit::Span => frame
                .child(img(picture).size_full().object_fit(ObjectFit::Cover))
                .into_any_element(),
            WallpaperFit::Fit => frame
                .child(img(picture).size_full().object_fit(ObjectFit::Contain))
                .into_any_element(),
            WallpaperFit::Stretch => frame
                .child(img(picture).size_full().object_fit(ObjectFit::Fill))
                .into_any_element(),
            WallpaperFit::Center => {
                let (w, h) = natural?;
                let (w, h) = (w as f32, h as f32);
                frame
                    .child(
                        img(picture)
                            .absolute()
                            .left(px((width as f32 - w) / 2. / scale))
                            .top(px((height as f32 - h) / 2. / scale))
                            .w(px(w / scale))
                            .h(px(h / scale))
                            .object_fit(ObjectFit::Fill),
                    )
                    .into_any_element()
            }
            WallpaperFit::Tile => {
                let (w, h) = natural?;
                let (w, h) = (w.max(1), h.max(1));
                let across = (width as u32).div_ceil(w);
                let down = (height as u32).div_ceil(h);
                let tile = (px(w as f32 / scale), px(h as f32 / scale));
                frame
                    .children((0..down).flat_map(|row| {
                        let picture = picture.clone();
                        (0..across).map(move |col| {
                            img(picture.clone())
                                .absolute()
                                .left(tile.0 * col as f32)
                                .top(tile.1 * row as f32)
                                .w(tile.0)
                                .h(tile.1)
                                .object_fit(ObjectFit::Fill)
                        })
                    }))
                    .into_any_element()
            }
        })
    }

    /// The span wallpaper: one picture over the box around all screens.
    fn span_wallpaper(&self, scale: f32) -> Option<AnyElement> {
        let picture = self
            .wallpaper
            .screens
            .iter()
            .find_map(|s| s.picture.clone())?;
        let left = self.wallpaper.screens.iter().map(|s| s.rect.0).min()?;
        let top = self.wallpaper.screens.iter().map(|s| s.rect.1).min()?;
        let right = self
            .wallpaper
            .screens
            .iter()
            .map(|s| s.rect.0 + s.rect.2)
            .max()?;
        let bottom = self
            .wallpaper
            .screens
            .iter()
            .map(|s| s.rect.1 + s.rect.3)
            .max()?;
        let at = |v: i32| px(v as f32 / scale);
        Some(
            div()
                .absolute()
                .left(at(left - self.origin.0))
                .top(at(top - self.origin.1))
                .w(at(right - left))
                .h(at(bottom - top))
                .child(img(picture).size_full().object_fit(ObjectFit::Cover))
                .into_any_element(),
        )
    }

    /// What the shell reported, for the fork's screenshots.
    fn diagnostics_view(&self, scale: f32) -> AnyElement {
        let lines = [
            format!(
                "view {:?} origin {:?} scale {scale}",
                self.view, self.origin
            ),
            format!(
                "items {} spacing {:?} icon {} first {:?}",
                self.layout.items.len(),
                self.layout.spacing,
                self.layout.icon_size,
                self.layout
                    .items
                    .iter()
                    .take(3)
                    .map(|i| i.at)
                    .collect::<Vec<_>>()
            ),
            format!(
                "wallpaper {:?} screens {:?}",
                self.wallpaper.fit,
                self.wallpaper
                    .screens
                    .iter()
                    .map(|s| (s.rect, s.picture.is_some()))
                    .collect::<Vec<_>>()
            ),
        ];
        div()
            .absolute()
            .right(px(16.))
            .bottom(px(16.))
            .p(px(8.))
            .bg(theme::paper())
            .text_color(theme::text())
            .text_size(theme::fs_12())
            .children(lines.into_iter().map(|line| div().child(line)))
            .into_any_element()
    }
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor().max(0.5);
        let (r, g, b) = self.wallpaper.background;
        let background = rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
        let cell = cell_size(&self.layout, scale);
        let icon = px(self.icon_side());
        let wallpaper: Vec<AnyElement> = if self.wallpaper.fit == WallpaperFit::Span {
            self.span_wallpaper(scale).into_iter().collect()
        } else {
            (0..self.wallpaper.screens.len())
                .filter_map(|ix| self.screen_wallpaper(ix, scale))
                .collect()
        };
        div()
            .id("desk")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(background)
            .font_family(LABEL_FONT)
            .children(wallpaper)
            .children(
                self.layout
                    .items
                    .iter()
                    .zip(&self.icons)
                    .map(|(item, image)| item_view(item, image.clone(), scale, cell, icon)),
            )
            .when(self.diagnostics, |d| d.child(self.diagnostics_view(scale)))
    }
}

/// An icon's cell, in logical pixels.
fn cell_size(layout: &DeskLayout, scale: f32) -> (Pixels, Pixels) {
    let (x, y) = layout.spacing;
    if x > 0 && y > 0 {
        (px(x as f32 / scale), px(y as f32 / scale))
    } else {
        (px(DEFAULT_CELL.0), px(DEFAULT_CELL.1))
    }
}

/// One icon with its label, at its place in the shell's view. The label is white with a soft
/// dark shadow, as the shell draws it, so it reads on any wallpaper.
fn item_view(
    item: &DeskItem,
    image: Option<Arc<RenderImage>>,
    scale: f32,
    cell: (Pixels, Pixels),
    icon: Pixels,
) -> AnyElement {
    let label = |color: Rgba| {
        div()
            .w_full()
            .text_size(theme::fs_12())
            .line_height(px(LABEL_LINE))
            .text_center()
            .line_clamp(2)
            .text_color(color)
            .child(item.name.clone())
    };
    // The position is the icon's left edge; the cell (the label's width) is centered on the icon.
    let left = px(item.at.0 as f32 / scale) - (cell.0 - icon) / 2.;
    div()
        .absolute()
        .left(left)
        .top(px(item.at.1 as f32 / scale))
        .w(cell.0)
        .flex()
        .flex_col()
        .items_center()
        .pt(px(ICON_TOP))
        .child(match image {
            Some(image) => img(image).size(icon).flex_none().into_any_element(),
            None => div().size(icon).flex_none().into_any_element(),
        })
        .child(
            div()
                .mt(px(LABEL_GAP))
                .w_full()
                .px(px(2.))
                .relative()
                .child(
                    div()
                        .absolute()
                        .top(px(1.))
                        .left(px(1.))
                        .w_full()
                        .px(px(2.))
                        .child(label(theme::desk_label_shadow())),
                )
                .child(label(theme::desk_label())),
        )
        .into_any_element()
}
