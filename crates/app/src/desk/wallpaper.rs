//! The desktop's wallpaper, drawn the way Windows places it: each screen's own picture, filled,
//! fitted, stretched, centered at its own size or tiled, or one picture spanning all screens, on
//! the background color.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{AnyElement, ObjectFit, RenderImage, div, img, prelude::*, px};

use crate::platform::desk::{Wallpaper, WallpaperFit};

/// The wallpaper laid out in the desktop's window.
pub(super) struct Placed<'a> {
    pub(super) wallpaper: &'a Wallpaper,
    /// Each screen's picture size in physical pixels, in the order of `wallpaper.screens`: what
    /// Center and Tile draw at.
    pub(super) natural: &'a [Option<(u32, u32)>],
    /// Each screen's picture made no bigger than it is drawn (Fill, Fit, Stretch; the first for
    /// Span): a photo of tens of megapixels kept whole would take a hundred megabytes. Until it
    /// is made, the screen shows the background color.
    pub(super) scaled: &'a [Option<Arc<RenderImage>>],
    /// Where the window's client area starts on the virtual screen (physical pixels).
    pub(super) origin: (i32, i32),
    /// Physical pixels per logical one.
    pub(super) scale: f32,
}

impl Placed<'_> {
    /// Every picture, as elements under the icons.
    pub(super) fn elements(&self) -> Vec<AnyElement> {
        if self.wallpaper.fit == WallpaperFit::Span {
            return self.span().into_iter().collect();
        }
        (0..self.wallpaper.screens.len())
            .filter_map(|ix| self.screen(ix))
            .collect()
    }

    fn at(&self, v: i32) -> gpui::Pixels {
        px(v as f32 / self.scale)
    }

    /// One screen's picture.
    fn screen(&self, ix: usize) -> Option<AnyElement> {
        let screen = self.wallpaper.screens.get(ix)?;
        let (left, top, width, height) = screen.rect;
        let frame = div()
            .absolute()
            .left(self.at(left - self.origin.0))
            .top(self.at(top - self.origin.1))
            .w(self.at(width))
            .h(self.at(height))
            .overflow_hidden();
        let picture = screen.picture.clone()?;
        let scale = self.scale;
        let scaled = || self.scaled.get(ix).cloned().flatten();
        Some(match self.wallpaper.fit {
            WallpaperFit::Fill | WallpaperFit::Span => frame
                .child(img(scaled()?).size_full().object_fit(ObjectFit::Cover))
                .into_any_element(),
            WallpaperFit::Fit => frame
                .child(img(scaled()?).size_full().object_fit(ObjectFit::Contain))
                .into_any_element(),
            WallpaperFit::Stretch => frame
                .child(img(scaled()?).size_full().object_fit(ObjectFit::Fill))
                .into_any_element(),
            WallpaperFit::Center => {
                let (w, h) = self.natural.get(ix).copied().flatten()?;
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
                let (w, h) = self.natural.get(ix).copied().flatten()?;
                frame
                    .children(tiles(&picture, (w, h), (width, height), scale))
                    .into_any_element()
            }
        })
    }

    /// One picture over the box around all screens.
    fn span(&self) -> Option<AnyElement> {
        let screens = &self.wallpaper.screens;
        let picture = self.scaled.first().cloned().flatten()?;
        let left = screens.iter().map(|s| s.rect.0).min()?;
        let top = screens.iter().map(|s| s.rect.1).min()?;
        let right = screens.iter().map(|s| s.rect.0 + s.rect.2).max()?;
        let bottom = screens.iter().map(|s| s.rect.1 + s.rect.3).max()?;
        Some(
            div()
                .absolute()
                .left(self.at(left - self.origin.0))
                .top(self.at(top - self.origin.1))
                .w(self.at(right - left))
                .h(self.at(bottom - top))
                .child(img(picture).size_full().object_fit(ObjectFit::Cover))
                .into_any_element(),
        )
    }
}

/// The pictures of `wallpaper`'s screens as they are drawn, each made no bigger than its screen
/// needs (see [`Placed::scaled`]): none for Center and Tile, which draw them at their own size.
/// A picture shared by screens of one size is read once. Background thread.
pub(super) fn scaled_pictures(
    wallpaper: &crate::platform::desk::Wallpaper,
) -> Vec<Option<Arc<RenderImage>>> {
    let fit = wallpaper.fit;
    if matches!(fit, WallpaperFit::Center | WallpaperFit::Tile) {
        return Vec::new();
    }
    let screens = &wallpaper.screens;
    // Span: one picture over the box around all screens.
    let wanted: Vec<(Option<PathBuf>, (u32, u32))> = if fit == WallpaperFit::Span {
        let left = screens.iter().map(|s| s.rect.0).min().unwrap_or(0);
        let top = screens.iter().map(|s| s.rect.1).min().unwrap_or(0);
        let right = screens
            .iter()
            .map(|s| s.rect.0 + s.rect.2)
            .max()
            .unwrap_or(0);
        let bottom = screens
            .iter()
            .map(|s| s.rect.1 + s.rect.3)
            .max()
            .unwrap_or(0);
        vec![(
            screens.iter().find_map(|s| s.picture.clone()),
            (size_of_side(right - left), size_of_side(bottom - top)),
        )]
    } else {
        screens
            .iter()
            .map(|s| {
                (
                    s.picture.clone(),
                    (size_of_side(s.rect.2), size_of_side(s.rect.3)),
                )
            })
            .collect()
    };
    let mut made: Vec<(Made, Arc<RenderImage>)> = Vec::new();
    wanted
        .into_iter()
        .map(|(picture, room)| {
            let picture = picture?;
            if let Some((_, image)) = made
                .iter()
                .find(|(key, _)| key.0 == picture && key.1 == room)
            {
                return Some(Arc::clone(image));
            }
            let image = scaled_picture(&picture, room, fit)?;
            made.push(((picture, room), Arc::clone(&image)));
            Some(image)
        })
        .collect()
}

/// A picture made for a room of this size (physical pixels).
type Made = (PathBuf, (u32, u32));

fn size_of_side(side: i32) -> u32 {
    u32::try_from(side).unwrap_or(0).max(1)
}

/// The picture at `path` no bigger than `fit` draws it in `room` (physical pixels): covering it
/// (Fill, Span), inside it (Fit), or exactly it (Stretch). Never made bigger than it is.
fn scaled_picture(path: &Path, room: (u32, u32), fit: WallpaperFit) -> Option<Arc<RenderImage>> {
    // By what the file holds: Windows' own copy of the wallpaper (`TranscodedWallpaper`) has
    // no extension.
    // No size limit: a photo of a hundred megapixels is read once and made small at once.
    let read = image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(image::ImageError::IoError)
        .and_then(|mut reader| {
            reader.no_limits();
            reader.decode()
        });
    let picture = match read {
        Ok(picture) => picture,
        Err(err) => {
            log::warn!("desktop: wallpaper {} not read: {err}", path.display());
            return None;
        }
    };
    let (width, height) = (picture.width().max(1), picture.height().max(1));
    let (to_w, to_h) = drawn_size((width, height), room, fit);
    let picture = if to_w < width || to_h < height {
        picture.resize_exact(to_w, to_h, image::imageops::FilterType::Triangle)
    } else {
        picture
    };
    let rgba = picture.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    // GPUI's pictures are BGRA.
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// The size a picture of `natural` pixels is drawn at in `room` by `fit`, at most its own.
fn drawn_size(natural: (u32, u32), room: (u32, u32), fit: WallpaperFit) -> (u32, u32) {
    let (w, h) = (f64::from(natural.0), f64::from(natural.1));
    let (rw, rh) = (f64::from(room.0), f64::from(room.1));
    let factor = match fit {
        WallpaperFit::Fill | WallpaperFit::Span => (rw / w).max(rh / h),
        WallpaperFit::Fit => (rw / w).min(rh / h),
        WallpaperFit::Stretch => return (room.0.min(natural.0), room.1.min(natural.1)),
        WallpaperFit::Center | WallpaperFit::Tile => 1.,
    }
    .min(1.);
    let side = |v: f64| {
        // Within u32 and at least a pixel: `v` is a picture side times at most 1.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a picture side times at most 1, rounded, at least 1"
        )]
        let side = (v * factor).round().max(1.) as u32;
        side
    };
    (side(w), side(h))
}

/// The copies of a tiled picture (`natural` in physical pixels) that cover a screen of `screen`
/// physical pixels, from its top left corner, as Windows tiles.
fn tiles(
    picture: &Path,
    natural: (u32, u32),
    screen: (i32, i32),
    scale: f32,
) -> impl Iterator<Item = AnyElement> {
    let (w, h) = (natural.0.max(1), natural.1.max(1));
    let across = u32::try_from(screen.0).unwrap_or(0).div_ceil(w);
    let down = u32::try_from(screen.1).unwrap_or(0).div_ceil(h);
    let (tile_w, tile_h) = (px(w as f32 / scale), px(h as f32 / scale));
    let picture = picture.to_path_buf();
    (0..down).flat_map(move |row| {
        let picture = picture.clone();
        (0..across).map(move |col| {
            img(picture.clone())
                .absolute()
                .left(tile_w * col as f32)
                .top(tile_h * row as f32)
                .w(tile_w)
                .h(tile_h)
                .object_fit(ObjectFit::Fill)
                .into_any_element()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_big_photo_is_kept_only_as_big_as_it_is_drawn() {
        // 6000x4000 on a 1920x1080 screen: covering it, the width fits and the height is cut.
        assert_eq!(
            drawn_size((6000, 4000), (1920, 1080), WallpaperFit::Fill),
            (1920, 1280)
        );
        assert_eq!(
            drawn_size((6000, 4000), (1920, 1080), WallpaperFit::Fit),
            (1620, 1080)
        );
        assert_eq!(
            drawn_size((6000, 4000), (1920, 1080), WallpaperFit::Stretch),
            (1920, 1080)
        );
        // A small picture isn't made bigger.
        assert_eq!(
            drawn_size((800, 600), (1920, 1080), WallpaperFit::Fill),
            (800, 600)
        );
    }
}
