//! The desktop's wallpaper, drawn the way Windows places it: each screen's own picture, filled,
//! fitted, stretched, centered at its own size or tiled, or one picture spanning all screens, on
//! the background color.

use std::path::Path;

use gpui::{AnyElement, ObjectFit, div, img, prelude::*, px};

use crate::platform::desk::{Wallpaper, WallpaperFit};

/// The wallpaper laid out in the desktop's window.
pub(super) struct Placed<'a> {
    pub(super) wallpaper: &'a Wallpaper,
    /// Each screen's picture size in physical pixels, in the order of `wallpaper.screens`: what
    /// Center and Tile draw at.
    pub(super) natural: &'a [Option<(u32, u32)>],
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
        let picture = screens.iter().find_map(|s| s.picture.clone())?;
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
