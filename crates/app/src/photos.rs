//! Prostor's photo viewer: a picture opened from the explorer shows in a window of its own, at
//! once and fast on a hard disk. The picture is decoded at the screen's size (a phone photo's JPEG
//! straight at a reduced size), the ones before and after it are decoded ahead, one at a time, so
//! stepping through a folder doesn't wait for the disk. Left and Right step in the folder's order,
//! the wheel zooms around the pointer (a zoom past the screen's size decodes the picture whole),
//! a drag pans, a double click goes between fitting the window and 100 %, R and Shift+R turn the
//! picture with Windows' own Rotate (lossless for a JPEG), Delete sends it to the Recycle Bin, F11
//! fills the screen, F5 shows the folder as slides; the bar sets the picture as the desktop
//! background or prints it with Windows' own commands. HEIC, HEIF and AVIF are drawn by Windows'
//! providers, a camera's raw file by the JPEG it carries. The window has Prostor's own title bar,
//! as Properties has.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement as _,
    Pixels, Point, Render, RenderImage, ScrollEvent, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, div,
    img, point, px, size,
};
use rust_i18n::t;

use crate::assets::Icon;
use crate::explorer::Services;
use crate::theme::{self, UiFont as _};

/// Largest picture file read whole (a camera's raw file is read in part).
const MAX_PHOTO_BYTES: u64 = 512 * 1024 * 1024;

/// The longest side a picture is decoded at for the screen, whatever the screen.
const SCREEN_SIDE_MAX: u32 = 3840;

/// The longest side a picture is decoded at once zoomed past the screen's size.
const WHOLE_SIDE_MAX: u32 = 12_000;

/// How much one wheel notch zooms.
const ZOOM_STEP: f32 = 1.15;

/// The furthest the picture zooms in, in screen pixels per picture pixel.
const ZOOM_MAX: f32 = 16.;

/// The crop frame's handles reach this far around its corners and sides (screen pixels).
const CROP_REACH: f32 = 12.;

/// The smallest crop frame, in the picture's own pixels.
const CROP_MIN: f32 = 16.;

/// The crop being set (C): the part kept, in the picture's own pixels as it is shown (upright),
/// and the drag changing it.
#[derive(Clone, Copy, Debug)]
struct Crop {
    /// Left, top, right, bottom.
    rect: [f32; 4],
    drag: Option<CropDrag>,
    /// The copy is being written.
    saving: bool,
}

/// A drag of the crop frame.
#[derive(Clone, Copy, Debug)]
struct CropDrag {
    /// The sides that follow the pointer: left, top, right, bottom (all four move the frame).
    sides: [bool; 4],
    /// Where it started (picture pixels) and the frame then.
    from: (f32, f32),
    rect: [f32; 4],
}

/// Which sides of the frame `rect` a press at `(x, y)` takes, `reach` around them (picture
/// pixels): a corner two, a side one, inside all four (a move); `None` outside (a new frame).
fn crop_grab(rect: [f32; 4], (x, y): (f32, f32), reach: f32) -> Option<[bool; 4]> {
    let [l, t, r, b] = rect;
    if x < l - reach || x > r + reach || y < t - reach || y > b + reach {
        return None;
    }
    let near = |a: f32, b: f32| (a - b).abs() <= reach;
    let sides = [near(x, l), near(y, t), near(x, r), near(y, b)];
    Some(if sides.contains(&true) {
        sides
    } else {
        [true; 4]
    })
}

/// The frame `rect` with its `sides` moved by `(dx, dy)`, kept inside a picture `size` big and
/// at least [`CROP_MIN`] across.
fn crop_dragged(
    rect: [f32; 4],
    sides: [bool; 4],
    (dx, dy): (f32, f32),
    (w, h): (f32, f32),
) -> [f32; 4] {
    let [l, t, r, b] = rect;
    if sides == [true; 4] {
        let dx = dx.max(-l).min(w - r);
        let dy = dy.max(-t).min(h - b);
        return [l + dx, t + dy, r + dx, b + dy];
    }
    let l = if sides[0] {
        (l + dx).min(r - CROP_MIN).max(0.)
    } else {
        l
    };
    let t = if sides[1] {
        (t + dy).min(b - CROP_MIN).max(0.)
    } else {
        t
    };
    let r = if sides[2] {
        (r + dx).max(l + CROP_MIN).min(w)
    } else {
        r
    };
    let b = if sides[3] {
        (b + dy).max(t + CROP_MIN).min(h)
    } else {
        b
    };
    [l, t, r, b]
}

/// Whether a picture at `path` can be cropped here: the formats read whole in this process (not
/// HEIC and AVIF, drawn by Windows, nor a camera's raw file).
fn croppable(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map_or_else(String::new, str::to_ascii_lowercase);
    !matches!(ext.as_str(), "heic" | "heif" | "hif" | "avif")
        && !arke_core::raw::is_raw_extension(&ext)
}

/// Writes the part `(x, y, w, h)` (upright pixels) of the picture at `path` as a copy beside it,
/// "name (cropped).jpg" (a PNG for the other formats), never over a file; the copy's path.
/// Background thread.
fn save_cropped(
    fs: &dyn arke_core::fs::Fs,
    path: &Path,
    (x, y, w, h): (u32, u32, u32, u32),
) -> Result<PathBuf, String> {
    use image::ImageDecoder as _;
    use std::io::Write as _;
    let bytes = fs.read(path, MAX_PHOTO_BYTES).map_err(|e| e.to_string())?;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_decoder()
        .map_err(|e| e.to_string())?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    picture.apply_orientation(orientation);
    let part = picture.crop_imm(x, y, w, h);
    let jpeg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "jfif"));
    let dir = path.parent().ok_or("no folder")?;
    let stem = path
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let stem = format!("{stem} ({})", t!("photos.cropped_suffix"));
    let name = arke_core::path::unique_file_name(&stem, if jpeg { "jpg" } else { "png" }, |n| {
        dir.join(n).exists()
    });
    let out = dir.join(name);
    let file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(&out)
        .map_err(|e| e.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    let written = if jpeg {
        part.to_rgb8()
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut writer,
                92,
            ))
    } else {
        part.write_with_encoder(image::codecs::png::PngEncoder::new(&mut writer))
    };
    if let Err(err) = written
        .map_err(|e| e.to_string())
        .and_then(|()| writer.flush().map_err(|e| e.to_string()))
    {
        drop(writer);
        let _ = std::fs::remove_file(&out);
        return Err(err);
    }
    Ok(out)
}

/// A point in the picture's own pixels, the picture's size there, and its scale on the screen.
type InPicture = ((f32, f32), (f32, f32), f32);

/// The margin a fitted picture keeps from the sheet's edges in a window (logical pixels).
const FIT_MARGIN: f32 = 16.;

/// How long each picture shows in a slide show.
const SLIDE_EVERY: std::time::Duration = std::time::Duration::from_secs(4);

/// The biggest picture fetched out of an archive or off a server to be shown.
pub(crate) const FETCH_MAX: u64 = 1 << 30;

/// Extensions of the pictures the viewer opens.
pub(crate) fn opens(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "jfif"
            | "gif"
            | "bmp"
            | "webp"
            | "tif"
            | "tiff"
            | "heic"
            | "heif"
            | "hif"
            | "avif"
    ) || arke_core::raw::is_raw_extension(&ext)
}

/// Opens the viewer on `path`; `order` is the folder's pictures in the explorer's order (`path`
/// among them), stepped through with Left and Right.
pub(crate) fn open(path: PathBuf, order: Vec<PathBuf>, services: Services, cx: &mut App) {
    crate::resident::leave();
    let mut files: Vec<PathBuf> = order.into_iter().filter(|p| opens(p)).collect();
    let index = files.iter().position(|p| *p == path).unwrap_or_else(|| {
        files.insert(0, path.clone());
        0
    });
    let title = name_of(&path);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
            None,
            size(theme::scaled_px(1100.), theme::scaled_px(760.)),
            cx,
        ))),
        // As Prostor's other windows: the title bar is drawn by us (`title_bar`).
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            ..Default::default()
        }),
        // Wide enough for the bar's tools in a row.
        window_min_size: Some(size(theme::scaled_px(640.), theme::scaled_px(420.))),
        window_background: if theme::mica() {
            gpui::WindowBackgroundAppearance::MicaBackdrop
        } else {
            gpui::WindowBackgroundAppearance::Opaque
        },
        focus: true,
        show: true,
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        #[cfg(windows)]
        if let Some(hwnd) = crate::shell::window_ref(window) {
            crate::platform::sys::label_app_window(hwnd);
        }
        cx.new(|cx| {
            let mut viewer = PhotoViewer {
                services,
                files,
                index,
                pictures: HashMap::new(),
                whole: None,
                failed: None,
                zoom: None,
                pan: point(px(0.), px(0.)),
                drag: None,
                stage: size(px(1.), px(1.)),
                stage_at: point(px(0.), px(0.)),
                loading: None,
                note: None,
                info: false,
                slides: None,
                crop: None,
                full_screen: false,
                focus: cx.focus_handle(),
            };
            viewer.load(window, cx);
            viewer
        })
    });
    match opened {
        Ok(handle) => {
            let _ = handle.update(cx, |viewer, window, cx| {
                window.focus(&viewer.focus, cx);
                window.activate_window();
                // Opened for Prostor's desktop, another process had the click: the viewer takes
                // the foreground (and the keys) as Start's launcher does.
                #[cfg(windows)]
                if let Some(me) = crate::shell::window_ref(window) {
                    crate::platform::desk::take_foreground(me);
                }
            });
        }
        Err(err) => log::warn!("photos: the window didn't open: {err}"),
    }
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// A picture as drawn: its image and its size in pixels (upright, as it is shown).
#[derive(Clone)]
struct Shown {
    image: Arc<RenderImage>,
    /// The width it was decoded at.
    width: u32,
    /// The picture's own size (it is decoded smaller for the screen).
    original: (u32, u32),
    /// When and with what it was taken, as its EXIF says ("13.05.2026 13:22 · Pixel 9 · f/1.7").
    taken: Option<String>,
}

/// The viewer's window.
pub(crate) struct PhotoViewer {
    services: Services,
    /// The folder's pictures, in the explorer's order.
    files: Vec<PathBuf>,
    index: usize,
    /// Decoded at the screen's size: the picture shown and the ones beside it.
    pictures: HashMap<PathBuf, Shown>,
    /// The picture shown, decoded whole, once zoomed past the screen's size.
    whole: Option<(PathBuf, Shown)>,
    /// The picture shown couldn't be read.
    failed: Option<PathBuf>,
    /// Screen pixels per picture pixel; `None`: fitted to the window.
    zoom: Option<f32>,
    /// The picture's offset from the middle of the stage, zoomed.
    pan: Point<Pixels>,
    /// A drag panning the picture: where it started and the pan then.
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    /// The stage's size at the last frame.
    stage: gpui::Size<Pixels>,
    /// Where the stage was drawn in the window at the last frame (under the title bar).
    stage_at: Point<Pixels>,
    loading: Option<Task<()>>,
    /// A word for the user ("This picture can't be turned").
    note: Option<SharedString>,
    /// The capture info shows over the picture (I).
    info: bool,
    /// A slide show (F5): the task stepping on, and whether it filled the screen itself (it gives
    /// the screen back when it stops).
    slides: Option<(Task<()>, bool)>,
    /// The crop being set (C).
    crop: Option<Crop>,
    /// The window fills the screen (as last drawn): a fitted picture takes it all.
    full_screen: bool,
    focus: FocusHandle,
}

impl Focusable for PhotoViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PhotoViewer {
    fn current(&self) -> Option<&PathBuf> {
        self.files.get(self.index)
    }

    /// The longest side to decode at for this screen.
    fn screen_side(window: &Window) -> u32 {
        let size = window.bounds().size;
        let longest = f32::from(size.width.max(size.height)) * window.scale_factor();
        (longest.round() as u32).clamp(640, SCREEN_SIDE_MAX)
    }

    /// Decodes the picture shown (if not yet), then the next and the previous one, one at a
    /// time, off the UI thread; the others are let go.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.current().cloned() else {
            return;
        };
        let near: Vec<PathBuf> = [
            Some(self.index),
            self.index.checked_add(1),
            self.index.checked_sub(1),
        ]
        .into_iter()
        .flatten()
        .filter_map(|i| self.files.get(i).cloned())
        .collect();
        self.pictures.retain(|path, _| near.contains(path));
        if self.whole.as_ref().is_some_and(|(p, _)| *p != current) {
            self.whole = None;
        }
        let wanted: Vec<PathBuf> = near
            .into_iter()
            .filter(|p| !self.pictures.contains_key(p))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let side = Self::screen_side(window);
        let services = self.services.clone();
        self.loading = Some(cx.spawn(async move |this, cx| {
            for path in wanted {
                let services = services.clone();
                let read = path.clone();
                let decoded = cx
                    .background_executor()
                    .spawn(async move { decode(&services, &read, side) })
                    .await;
                let keep = this.update(cx, |this, cx| {
                    match decoded {
                        Some(shown) => {
                            this.pictures.insert(path.clone(), shown);
                            if this.failed.as_ref() == Some(&path) {
                                this.failed = None;
                            }
                        }
                        None => {
                            if this.current() == Some(&path) {
                                this.failed = Some(path.clone());
                            }
                        }
                    }
                    cx.notify();
                });
                if keep.is_err() {
                    return;
                }
            }
        }));
    }

    /// The picture shown, decoded whole, for a zoom past the screen's size.
    fn load_whole(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        if self.whole.as_ref().is_some_and(|(p, _)| *p == path) {
            return;
        }
        let services = self.services.clone();
        let read = path.clone();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode(&services, &read, WHOLE_SIDE_MAX) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(shown) = decoded
                    && this.current() == Some(&path)
                {
                    this.whole = Some((path, shown));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn step(&mut self, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if to >= self.files.len() || to == self.index {
            return;
        }
        self.index = to;
        self.zoom = None;
        self.pan = point(px(0.), px(0.));
        self.note = None;
        self.failed = None;
        if let Some(path) = self.current() {
            window.set_window_title(&name_of(path));
        }
        self.load(window, cx);
        cx.notify();
    }

    /// The picture as drawn now: whole when zoomed past the screen's and ready, else the
    /// screen-sized one.
    fn shown(&self) -> Option<&Shown> {
        let path = self.current()?;
        self.whole
            .as_ref()
            .filter(|(p, _)| p == path)
            .map(|(_, s)| s)
            .or_else(|| self.pictures.get(path))
    }

    /// A point of the window (the pointer's) from the stage's middle, as [`Self::zoom_by`] takes it.
    fn off_middle(&self, at: Point<Pixels>) -> Point<Pixels> {
        point(
            at.x - self.stage_at.x - self.stage.width / 2.,
            at.y - self.stage_at.y - self.stage.height / 2.,
        )
    }

    /// The title bar, drawn as Prostor's other windows draw theirs (Properties): the picture's
    /// name, and the window's buttons as the explorer's.
    fn title_bar(&self, window: &Window) -> gpui::AnyElement {
        let name = self.current().map_or_else(String::new, |p| name_of(p));
        div()
            .flex_none()
            .h(theme::scaled_px(44.))
            .flex()
            .items_center()
            .child(
                div()
                    .id("photo-titlebar")
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        gpui::svg()
                            .path(Icon::Image.path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_13())
                            .text_color(theme::text_muted())
                            .child(name),
                    ),
            )
            .child(
                div()
                    .pr(theme::s_8())
                    .child(crate::explorer::caption_buttons(window)),
            )
            .into_any_element()
    }

    /// The scale that fits the picture in the stage (never larger than its own pixels).
    fn fit(&self, shown: &Shown) -> f32 {
        // A margin around it, as Windows' Photos leaves one, but not over the whole screen.
        let margin = if self.full_screen {
            0.
        } else {
            f32::from(theme::scaled_px(FIT_MARGIN)) * 2.
        };
        let w = (f32::from(self.stage.width) - margin).max(1.);
        let h = (f32::from(self.stage.height) - margin).max(1.);
        (w / shown.original.0.max(1) as f32)
            .min(h / shown.original.1.max(1) as f32)
            .min(1.)
    }

    /// Zooms by `factor` around `at` (a point of the stage, from its middle).
    fn zoom_by(&mut self, factor: f32, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(shown) = self.shown().cloned() else {
            return;
        };
        let fit = self.fit(&shown);
        let now = self.zoom.unwrap_or(fit);
        let next = (now * factor).clamp(fit.min(1.), ZOOM_MAX);
        // The point under the pointer stays under it.
        let k = next / now;
        self.pan = point(
            at.x - (at.x - self.pan.x) * k,
            at.y - (at.y - self.pan.y) * k,
        );
        if (next - fit).abs() < 1e-3 {
            self.zoom = None;
            self.pan = point(px(0.), px(0.));
        } else {
            self.zoom = Some(next);
        }
        // Drawn bigger than the screen-sized picture: the picture whole.
        if next * shown.original.0 as f32 > shown.width as f32 * 1.05 && self.whole.is_none() {
            self.load_whole(cx);
        }
        cx.notify();
    }

    /// Turns the picture shown with Windows' own Rotate (`clockwise` or not), then reads it again.
    fn turn(&mut self, clockwise: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let verb = if clockwise { "rotate90" } else { "rotate270" };
        let target = path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let turned = cx
                .background_executor()
                .spawn(async move {
                    crate::shell::run_menu_verb(&*shell, std::slice::from_ref(&target), verb, None)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if matches!(turned, Ok(true)) {
                    this.pictures.remove(&path);
                    this.whole = None;
                    this.zoom = None;
                    this.pan = point(px(0.), px(0.));
                    this.load(window, cx);
                } else {
                    log::info!("photos: {} not turned ({turned:?})", path.display());
                    this.note = Some(t!("photos.cant_turn").into_owned().into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Where the picture `shown` is drawn on the stage: its top left, and screen pixels per
    /// picture pixel.
    fn placed(&self, shown: &Shown) -> (f32, f32, f32) {
        let scale = self.zoom.unwrap_or_else(|| self.fit(shown));
        let w = shown.original.0 as f32 * scale;
        let h = shown.original.1 as f32 * scale;
        let left = (f32::from(self.stage.width) - w) / 2. + f32::from(self.pan.x);
        let top = (f32::from(self.stage.height) - h) / 2. + f32::from(self.pan.y);
        (left, top, scale)
    }

    /// A point of the window (the pointer) in the picture's own pixels, kept inside it; and the
    /// picture's size and its scale on the screen.
    fn in_picture(&self, at: Point<Pixels>) -> Option<InPicture> {
        let shown = self.shown()?;
        let (left, top, scale) = self.placed(shown);
        let size = (shown.original.0 as f32, shown.original.1 as f32);
        let x = (f32::from(at.x - self.stage_at.x) - left) / scale;
        let y = (f32::from(at.y - self.stage_at.y) - top) / scale;
        Some(((x.max(0.).min(size.0), y.max(0.).min(size.1)), size, scale))
    }

    /// Crop (C): a frame over the whole picture, fitted to the window, to drag in.
    fn start_crop(&mut self, cx: &mut Context<Self>) {
        let (Some(path), Some(shown)) = (self.current(), self.shown()) else {
            return;
        };
        if !croppable(path) {
            self.note = Some(t!("photos.cant_crop").into_owned().into());
            cx.notify();
            return;
        }
        let rect = [0., 0., shown.original.0 as f32, shown.original.1 as f32];
        // A slide show stops: the picture stays to be cropped.
        self.slides = None;
        self.zoom = None;
        self.pan = point(px(0.), px(0.));
        self.note = None;
        self.crop = Some(Crop {
            rect,
            drag: None,
            saving: false,
        });
        cx.notify();
    }

    /// A press on the stage while cropping: a corner or a side of the frame, the frame to move,
    /// or a new frame from here.
    fn crop_press(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(((x, y), (w, h), scale)) = self.in_picture(at) else {
            return;
        };
        let Some(crop) = self.crop.as_mut().filter(|c| !c.saving) else {
            return;
        };
        let (sides, rect) = match crop_grab(crop.rect, (x, y), CROP_REACH / scale) {
            Some(sides) => (sides, crop.rect),
            None => (
                [false, false, true, true],
                [x, y, (x + CROP_MIN).min(w), (y + CROP_MIN).min(h)],
            ),
        };
        crop.rect = rect;
        crop.drag = Some(CropDrag {
            sides,
            from: (x, y),
            rect,
        });
        cx.notify();
    }

    /// The pointer moving with the frame taken.
    fn crop_move(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(((x, y), size, _)) = self.in_picture(at) else {
            return;
        };
        let Some(crop) = self.crop.as_mut() else {
            return;
        };
        if let Some(drag) = crop.drag {
            crop.rect = crop_dragged(
                drag.rect,
                drag.sides,
                (x - drag.from.0, y - drag.from.1),
                size,
            );
            cx.notify();
        }
    }

    /// Saves the part in the frame as a copy beside the picture and shows it.
    fn save_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let Some(crop) = self.crop.as_mut().filter(|c| !c.saving) else {
            return;
        };
        crop.saving = true;
        let [l, t, r, b] = crop.rect;
        let whole = |v: f32| v.round().max(0.) as u32;
        let part = (whole(l), whole(t), whole(r - l).max(1), whole(b - t).max(1));
        let fs = Arc::clone(&self.services.fs);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let source = path.clone();
            let made = cx
                .background_executor()
                .spawn(async move { save_cropped(&*fs, &source, part) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.crop = None;
                match made {
                    Ok(copy) => {
                        let at = (this.index + 1).min(this.files.len());
                        this.files.insert(at, copy.clone());
                        this.step(at, window, cx);
                        this.note = Some(
                            t!("photos.cropped_saved", name = name_of(&copy))
                                .into_owned()
                                .into(),
                        );
                    }
                    Err(err) => {
                        log::info!("photos: {} not cropped: {err}", path.display());
                        this.note = Some(t!("photos.cant_crop").into_owned().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The frame over the picture while cropping: the rest dimmed, the frame, its thirds and its
    /// handles. Draws nothing that takes the pointer: the stage's handlers do.
    fn crop_overlay(&self) -> Option<gpui::AnyElement> {
        let crop = self.crop?;
        let shown = self.shown()?;
        let (left, top, scale) = self.placed(shown);
        let [l, t, r, b] = crop.rect;
        let (x0, y0, x1, y1) = (
            left + l * scale,
            top + t * scale,
            left + r * scale,
            top + b * scale,
        );
        let (sw, sh) = (f32::from(self.stage.width), f32::from(self.stage.height));
        let shade = |x: f32, y: f32, w: f32, h: f32| {
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w.max(0.)))
                .h(px(h.max(0.)))
                .bg(theme::video_scrim())
        };
        let line = |x: f32, y: f32, w: f32, h: f32| {
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .bg(theme::video_ink())
                .opacity(0.35)
        };
        let knob = |x: f32, y: f32| {
            let side = 10.;
            div()
                .absolute()
                .left(px(x - side / 2.))
                .top(px(y - side / 2.))
                .size(px(side))
                .rounded(px(2.))
                .bg(theme::video_ink())
        };
        let (w, h) = (x1 - x0, y1 - y0);
        let (mx, my) = (x0 + w / 2., y0 + h / 2.);
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(shade(0., 0., sw, y0))
                .child(shade(0., y1, sw, sh - y1))
                .child(shade(0., y0, x0, h))
                .child(shade(x1, y0, sw - x1, h))
                .child(line(x0 + w / 3., y0, 1., h))
                .child(line(x0 + w * 2. / 3., y0, 1., h))
                .child(line(x0, y0 + h / 3., w, 1.))
                .child(line(x0, y0 + h * 2. / 3., w, 1.))
                .child(
                    div()
                        .absolute()
                        .left(px(x0))
                        .top(px(y0))
                        .w(px(w))
                        .h(px(h))
                        .border_2()
                        .border_color(theme::video_ink()),
                )
                .children(
                    [
                        (x0, y0),
                        (mx, y0),
                        (x1, y0),
                        (x1, my),
                        (x1, y1),
                        (mx, y1),
                        (x0, y1),
                        (x0, my),
                    ]
                    .map(|(x, y)| knob(x, y)),
                )
                .into_any_element(),
        )
    }

    /// The bar while cropping: Cancel, the size kept, Save a copy.
    fn crop_bar(crop: Crop, cx: &mut Context<Self>) -> gpui::AnyElement {
        use crate::components::{Button, ButtonVariant};
        let [l, t, r, b] = crop.rect;
        let size = format!("{} × {}", (r - l).round(), (b - t).round());
        div()
            .absolute()
            .bottom(theme::s_16())
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .px(theme::s_8())
                    .py(theme::s_6())
                    .rounded(theme::r_12())
                    .bg(theme::overlay())
                    .shadow(theme::elev_menu())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("crop-cancel", t!("confirm.cancel").into_owned()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                                this.crop = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .px(theme::s_8())
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(size),
                    )
                    .child(
                        Button::new("crop-save", t!("photos.save_copy").into_owned())
                            .variant(ButtonVariant::Primary)
                            .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                                this.save_crop(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Starts a slide show (full screen, the next picture every [`SLIDE_EVERY`], round to the
    /// first after the last), or stops the one showing.
    fn toggle_slides(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, filled)) = self.slides.take() {
            if filled && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            cx.notify();
            return;
        }
        let filled = !window.is_fullscreen();
        if filled {
            window.toggle_fullscreen();
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SLIDE_EVERY).await;
                let stepped = this.update_in(cx, |this, window, cx| {
                    // Round to the first after the last.
                    let next = (this.index + 1) % this.files.len().max(1);
                    this.step(next, window, cx);
                });
                if stepped.is_err() {
                    return;
                }
            }
        });
        self.slides = Some((task, filled));
        cx.notify();
    }

    /// Runs Windows' own command `verb` of the picture's menu on the picture shown ("Set as
    /// desktop background", "Print"), off the UI thread; a word when it didn't run.
    fn picture_verb(&mut self, verb: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let owner = crate::shell::window_ref(window);
        cx.spawn_in(window, async move |this, cx| {
            let target = path.clone();
            let ran = cx
                .background_executor()
                .spawn(async move {
                    crate::shell::run_menu_verb(&*shell, std::slice::from_ref(&target), verb, owner)
                })
                .await;
            if !matches!(ran, Ok(true)) {
                log::info!("photos: {verb} didn't run on {} ({ran:?})", path.display());
                let _ = this.update(cx, |this, cx| {
                    this.note = Some(t!("photos.cant_do").into_owned().into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The picture shown becomes the desktop's, set with Windows' own call (not the shell's menu
    /// command, which expired at times and left Prostor's desktop on the old picture).
    fn set_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let target = path.clone();
            let set = cx
                .background_executor()
                .spawn(async move { set_wallpaper(&target) })
                .await;
            if !set {
                log::info!("photos: {} didn't become the wallpaper", path.display());
                let _ = this.update(cx, |this, cx| {
                    this.note = Some(t!("photos.cant_do").into_owned().into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Sends the picture shown to the Recycle Bin and shows the next one.
    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let owner = crate::shell::window_ref(window);
        let gone = path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let op = crate::shell::FileOp::Delete {
                paths: vec![gone],
                recycle: true,
            };
            let done = cx
                .background_executor()
                .spawn(async move { shell.file_op(&op, owner) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if done.is_err() {
                    return;
                }
                this.pictures.remove(&path);
                if let Some(at) = this.files.iter().position(|p| *p == path) {
                    this.files.remove(at);
                }
                if this.files.is_empty() {
                    window.remove_window();
                    return;
                }
                this.index = this.index.min(this.files.len() - 1);
                if let Some(path) = this.current() {
                    window.set_window_title(&name_of(path));
                }
                this.zoom = None;
                this.pan = point(px(0.), px(0.));
                this.load(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        // Cropping: Enter saves the copy, Esc leaves the picture as it is; nothing else.
        if self.crop.is_some() {
            match keys.key.as_str() {
                "enter" => self.save_crop(window, cx),
                "escape" => {
                    self.crop = None;
                    cx.notify();
                }
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        let shift = keys.modifiers.shift;
        let last = self.files.len().saturating_sub(1);
        match keys.key.as_str() {
            "right" | "space" | "pagedown" => self.step(self.index + 1, window, cx),
            "left" | "backspace" | "pageup" => {
                if let Some(to) = self.index.checked_sub(1) {
                    self.step(to, window, cx);
                }
            }
            "home" => self.step(0, window, cx),
            "end" => self.step(last, window, cx),
            "r" => self.turn(!shift, window, cx),
            "delete" => self.delete(window, cx),
            "f11" | "f" => window.toggle_fullscreen(),
            "f5" => self.toggle_slides(window, cx),
            "c" => self.start_crop(cx),
            "i" => {
                self.info = !self.info;
                cx.notify();
            }
            "escape" if self.slides.is_some() => self.toggle_slides(window, cx),
            "escape" => {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                } else {
                    window.remove_window();
                }
            }
            "+" | "=" => self.zoom_by(ZOOM_STEP, point(px(0.), px(0.)), cx),
            "-" => self.zoom_by(1. / ZOOM_STEP, point(px(0.), px(0.)), cx),
            "0" => {
                self.zoom = None;
                self.pan = point(px(0.), px(0.));
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The bar under the picture: back, the place in the folder, next, the turns, delete and
    /// full screen.
    #[expect(
        clippy::too_many_lines,
        reason = "the bar's tools in order: back, the place, next, the turns, delete, full screen"
    )]
    fn bar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        use crate::components::{IconButton, IconButtonSize};
        // Each with its name as a tip too (Artur: no tips on the viewer's buttons).
        let tool = |id: &'static str, icon: Icon, label: SharedString| {
            IconButton::new(id, icon, label.clone())
                .size(IconButtonSize::Medium)
                .quiet()
                .tooltip(crate::workspace::tooltip(label))
                .into_div()
        };
        let place = format!("{} / {}", self.index + 1, self.files.len());
        // The picture's own size, and how big it is drawn against it.
        let detail = self.shown().map(|s| {
            let percent = (self.zoom.unwrap_or_else(|| self.fit(s)) * 100.).round();
            format!("{} × {} · {percent}%", s.original.0, s.original.1)
        });
        let fullscreen = window.is_fullscreen();
        if let Some(crop) = self.crop {
            return Self::crop_bar(crop, cx);
        }
        div()
            .absolute()
            .bottom(theme::s_16())
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .px(theme::s_8())
                    .py(theme::s_4())
                    .rounded(theme::r_12())
                    .bg(theme::overlay())
                    .shadow(theme::elev_menu())
                    // A quick second click on a button is a double click: it is the button's,
                    // not the stage's (which would zoom the picture as it steps), nor a drag.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        tool("photo-back", Icon::ArrowLeft, t!("photos.back").into()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                                if let Some(to) = this.index.checked_sub(1) {
                                    this.step(to, window, cx);
                                }
                            }),
                        ),
                    )
                    .child(
                        div()
                            .px(theme::s_8())
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(place),
                    )
                    .child(
                        tool("photo-next", Icon::ArrowRight, t!("photos.next").into()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                                this.step(this.index + 1, window, cx);
                            }),
                        ),
                    )
                    .child(div().w(px(1.)).h(theme::s_16()).bg(theme::line()))
                    .child(
                        tool(
                            "photo-turn-left",
                            Icon::RotateLeft,
                            t!("photos.turn_left").into(),
                        )
                        .on_click(cx.listener(
                            |this, _: &gpui::ClickEvent, window, cx| {
                                this.turn(false, window, cx);
                            },
                        )),
                    )
                    .child(
                        tool(
                            "photo-turn-right",
                            Icon::RotateRight,
                            t!("photos.turn_right").into(),
                        )
                        .on_click(cx.listener(
                            |this, _: &gpui::ClickEvent, window, cx| {
                                this.turn(true, window, cx);
                            },
                        )),
                    )
                    .child(
                        tool("photo-crop", Icon::Crop, t!("photos.crop").into()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                                this.start_crop(cx);
                            }),
                        ),
                    )
                    .child(
                        tool("photo-delete", Icon::Trash, t!("photos.delete").into()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                                this.delete(window, cx);
                            }),
                        ),
                    )
                    .child(
                        tool("photo-info", Icon::Info, t!("photos.info").into()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                                this.info = !this.info;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        tool(
                            "photo-full-screen",
                            if fullscreen {
                                Icon::FullscreenExit
                            } else {
                                Icon::Fullscreen
                            },
                            t!("photos.full_screen").into(),
                        )
                        .on_click(|_, window, _| window.toggle_fullscreen()),
                    )
                    .child(
                        tool(
                            "photo-slides",
                            if self.slides.is_some() {
                                Icon::Pause
                            } else {
                                Icon::PlayBadge
                            },
                            t!("photos.slide_show").into(),
                        )
                        .on_click(cx.listener(
                            |this, _: &gpui::ClickEvent, window, cx| {
                                this.toggle_slides(window, cx);
                            },
                        )),
                    )
                    .child(div().w(px(1.)).h(theme::s_16()).bg(theme::line()))
                    .child(
                        tool(
                            "photo-background",
                            Icon::KfDesktop,
                            t!("photos.set_background").into(),
                        )
                        .on_click(cx.listener(
                            |this, _: &gpui::ClickEvent, window, cx| {
                                this.set_background(window, cx);
                            },
                        )),
                    )
                    .child(
                        tool("photo-print", Icon::Printer, t!("photos.print").into()).on_click(
                            cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                                this.picture_verb("print", window, cx);
                            }),
                        ),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .px(theme::s_8())
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .child(detail),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// Reads and decodes the picture at `path` at `side` at most: Windows' provider for HEIC, HEIF
/// and AVIF, a raw file's own JPEG, the picture itself otherwise. Background thread.
fn decode(services: &Services, path: &Path, side: u32) -> Option<Shown> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map_or_else(String::new, str::to_ascii_lowercase);
    let started = std::time::Instant::now();
    // The picture, and its own size where the decoder says it (else the size decoded).
    let picture = if matches!(ext.as_str(), "heic" | "heif" | "hif" | "avif") {
        services
            .shell
            .video_thumbnail(path, side)
            .ok()
            .flatten()
            .map(|t| (t, None, None))
    } else if arke_core::raw::is_raw_extension(&ext) {
        arke_core::thumbs::raw_photo(&*services.fs, path, side).map(|p| {
            (
                p.image,
                Some((p.width, p.height)),
                taken_line(p.info.as_ref()),
            )
        })
    } else {
        let bytes = services.fs.read(path, MAX_PHOTO_BYTES).ok()?;
        arke_core::thumbs::decode_photo(&bytes, side).ok().map(|p| {
            (
                p.image,
                Some((p.width, p.height)),
                taken_line(p.info.as_ref()),
            )
        })
    };
    let Some((picture, original, taken)) = picture else {
        log::info!("photos: {} not read", path.display());
        return None;
    };
    let width = picture.width;
    let original = original.unwrap_or((picture.width, picture.height));
    let took = started.elapsed();
    if took.as_millis() >= 300 {
        log::info!("photos: {} read in {took:?} at {side}", path.display());
    }
    Some(Shown {
        image: crate::media::to_render_image(picture)?,
        width,
        original,
        taken,
    })
}

/// The capture line from a photo's EXIF: when, the camera, the exposure, as far as it says.
fn taken_line(info: Option<&arke_core::exif::PhotoInfo>) -> Option<String> {
    let info = info?;
    let parts: Vec<&str> = [&info.taken, &info.camera, &info.exposure]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl Render for PhotoViewer {
    #[expect(
        clippy::too_many_lines,
        reason = "the stage, the picture, the wheel, the press, the drag and the bar in order"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Before the picture is placed: a fitted one takes the whole screen.
        self.full_screen = window.is_fullscreen();
        let stage = self.stage;
        let picture = self.shown().cloned().map(|shown| {
            let scale = self.zoom.unwrap_or_else(|| self.fit(&shown));
            // The picture's own pixels are drawn at `scale` logical pixels each, whichever
            // decode of it is shown.
            let w = px(shown.original.0 as f32 * scale);
            let h = px(shown.original.1 as f32 * scale);
            let left = (stage.width - w) / 2. + self.pan.x;
            let top = (stage.height - h) / 2. + self.pan.y;
            img(shown.image)
                .absolute()
                .left(left)
                .top(top)
                .w(w)
                .h(h)
                .object_fit(ObjectFit::Fill)
        });
        let failed = self.failed.is_some() && self.shown().is_none();
        let bar = self.bar(window, cx);
        let note = self.note.clone();
        let taken = self
            .info
            .then(|| self.shown().and_then(|s| s.taken.clone()))
            .flatten();
        // Full screen, the picture has the whole screen; windowed, it lies on a rounded sheet
        // under Prostor's own title bar, as a folder does in the explorer.
        let fullscreen = self.full_screen;
        let title = (!fullscreen).then(|| self.title_bar(window));
        let stage_view = div()
            .id("photo-stage")
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            // Black around the picture, as photo viewers and Prostor's video player show it.
            .bg(theme::video_stage())
            .when(!fullscreen, |d| {
                d.mx(theme::s_8()).mb(theme::s_8()).rounded(theme::r_12())
            })
            .child(
                gpui::canvas(
                    {
                        let view = cx.entity().downgrade();
                        move |bounds, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.stage != bounds.size || this.stage_at != bounds.origin {
                                    this.stage = bounds.size;
                                    this.stage_at = bounds.origin;
                                    cx.notify();
                                }
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(picture)
            .children(self.crop_overlay())
            .when(failed, |d| {
                d.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(theme::text_muted())
                        .child(t!("photos.cant_show").into_owned()),
                )
            })
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                if this.crop.is_some() {
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height()).y;
                let notches = f32::from(delta) / f32::from(window.line_height()) / 3.;
                if notches.abs() < f32::EPSILON {
                    return;
                }
                let at = this.off_middle(event.position);
                this.zoom_by(ZOOM_STEP.powf(notches), at, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if this.crop.is_some() {
                        this.crop_press(event.position, cx);
                        return;
                    }
                    if event.click_count >= 2 {
                        // Fit, or the picture's own pixels where the pointer is.
                        if this.zoom.is_some() {
                            this.zoom = None;
                            this.pan = point(px(0.), px(0.));
                            cx.notify();
                        } else if let Some(shown) = this.shown().cloned() {
                            let fit = this.fit(&shown);
                            let at = this.off_middle(event.position);
                            this.zoom_by(1. / fit, at, cx);
                        }
                        return;
                    }
                    this.drag = Some((event.position, this.pan));
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.crop.is_some() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.crop_move(event.position, cx);
                    }
                    return;
                }
                if let Some((from, pan)) = this.drag
                    && event.pressed_button == Some(MouseButton::Left)
                    && this.zoom.is_some()
                {
                    this.pan = point(
                        pan.x + event.position.x - from.x,
                        pan.y + event.position.y - from.y,
                    );
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                    this.drag = None;
                    if let Some(crop) = this.crop.as_mut() {
                        crop.drag = None;
                    }
                }),
            )
            .child(bar)
            .when_some(taken, |d, taken| {
                d.child(
                    div()
                        .absolute()
                        .top(theme::s_12())
                        .left(theme::s_12())
                        .px(theme::s_12())
                        .py(theme::s_6())
                        .rounded(theme::r_8())
                        .bg(theme::video_scrim())
                        .text_color(theme::video_ink())
                        .text_size(theme::fs_12())
                        .child(taken),
                )
            })
            .when_some(note, |d, note| {
                d.child(
                    div()
                        .absolute()
                        .top(theme::s_16())
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(theme::s_12())
                                .py(theme::s_6())
                                .rounded(theme::r_8())
                                .bg(theme::overlay())
                                .text_size(theme::fs_12())
                                .child(note),
                        ),
                )
            });
        div()
            .id("photo-viewer")
            .track_focus(&self.focus)
            .key_context("PhotoViewer")
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .ui_font()
            .text_color(theme::text())
            .bg(if fullscreen {
                theme::video_stage()
            } else {
                theme::frame()
            })
            .children(title)
            .child(stage_view)
    }
}

/// Windows' "set as desktop background" ([`crate::platform::desk::set_wallpaper`]); elsewhere the
/// shell's own command is the way.
#[cfg(windows)]
fn set_wallpaper(path: &Path) -> bool {
    crate::platform::desk::set_wallpaper(path)
}

#[cfg(not(windows))]
fn set_wallpaper(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod crop_tests {
    use super::{CROP_MIN, crop_dragged, crop_grab};

    /// A press near a corner takes its two sides, near a side that one, inside the frame all
    /// four (a move), and outside none (a new frame).
    #[test]
    fn a_press_takes_the_corner_the_side_or_the_whole_frame() {
        let rect = [100., 100., 300., 200.];
        assert_eq!(
            crop_grab(rect, (102., 98.), 6.),
            Some([true, true, false, false])
        );
        assert_eq!(
            crop_grab(rect, (200., 203.), 6.),
            Some([false, false, false, true])
        );
        assert_eq!(crop_grab(rect, (200., 150.), 6.), Some([true; 4]));
        assert_eq!(crop_grab(rect, (20., 20.), 6.), None);
    }

    /// The frame moves whole inside the picture, and a side stops at the picture's edge and short
    /// of the other side.
    #[test]
    fn the_frame_stays_in_the_picture_and_never_turns_inside_out() {
        let size = (400., 300.);
        let rect = [100., 100., 300., 200.];
        assert_eq!(
            crop_dragged(rect, [true; 4], (500., -500.), size),
            [200., 0., 400., 100.]
        );
        let left = crop_dragged(rect, [true, false, false, false], (500., 0.), size);
        assert!((left[0] - (300. - CROP_MIN)).abs() < 1e-3, "{left:?}");
        let right = crop_dragged(rect, [false, false, true, false], (500., 0.), size);
        assert!((right[2] - 400.).abs() < 1e-3, "{right:?}");
    }
}
