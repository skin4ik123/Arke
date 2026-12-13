//! Live pictures of windows (DWM thumbnails), for the taskbar's list of an app's windows, as
//! Windows' taskbar shows them: the desktop compositor draws the window into a rectangle of
//! another, as it is now, at no cost to the taskbar's own drawing.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};

use crate::types::WindowRef;

/// A window's picture drawn into another window; gone on drop.
#[derive(Debug)]
pub struct Preview(isize);

impl Preview {
    /// Draws `source` into `dest` (a top-level window), not shown until [`Self::show`].
    pub fn new(dest: WindowRef, source: WindowRef) -> Option<Self> {
        // SAFETY: plain DWM call; windows gone since fail it.
        let id = unsafe { DwmRegisterThumbnail(to_hwnd(dest), to_hwnd(source)) }.ok()?;
        Some(Self(id))
    }

    /// The source window's size in pixels.
    pub fn source_size(&self) -> Option<(i32, i32)> {
        // SAFETY: plain DWM call on our thumbnail.
        let size = unsafe { DwmQueryThumbnailSourceSize(self.0) }.ok()?;
        Some((size.cx, size.cy))
    }

    /// Shows the picture in `(left, top, right, bottom)` of the destination's client area, in
    /// its pixels; `None` hides it.
    pub fn show(&self, place: Option<(i32, i32, i32, i32)>) {
        self.show_faded(place, u8::MAX);
    }

    /// As [`Self::show`], drawn at `opacity` (0 to 255).
    pub fn show_faded(&self, place: Option<(i32, i32, i32, i32)>, opacity: u8) {
        self.show_part(place, None, opacity);
    }

    /// As [`Self::show_faded`], drawing only `part` of the source window (`left, top, right,
    /// bottom` from its corner, in its pixels): the part that shows, without the invisible
    /// resize border. `None`: all of it.
    pub fn show_part(
        &self,
        place: Option<(i32, i32, i32, i32)>,
        part: Option<(i32, i32, i32, i32)>,
        opacity: u8,
    ) {
        let (left, top, right, bottom) = place.unwrap_or_default();
        let (sl, st, sr, sb) = part.unwrap_or_default();
        let mut flags = DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY;
        if part.is_some() {
            flags |= DWM_TNP_RECTSOURCE;
        }
        let properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: flags,
            rcDestination: RECT {
                left,
                top,
                right,
                bottom,
            },
            rcSource: RECT {
                left: sl,
                top: st,
                right: sr,
                bottom: sb,
            },
            opacity,
            fVisible: place.is_some().into(),
            ..Default::default()
        };
        // SAFETY: plain DWM call on our thumbnail; `properties` outlives it.
        let _ = unsafe { DwmUpdateThumbnailProperties(self.0, &raw const properties) };
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // SAFETY: our thumbnail, unregistered once.
        let _ = unsafe { DwmUnregisterThumbnail(self.0) };
    }
}

/// `(width, height)` fitted inside `room` (left, top, right, bottom), keeping its proportions,
/// centred.
pub fn fit(
    (width, height): (i32, i32),
    (left, top, right, bottom): (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (room_w, room_h) = (right - left, bottom - top);
    if width <= 0 || height <= 0 || room_w <= 0 || room_h <= 0 {
        return (left, top, left, top);
    }
    // Never larger than the window itself.
    let scale = (f64::from(room_w) / f64::from(width))
        .min(f64::from(room_h) / f64::from(height))
        .min(1.);
    let (w, h) = (
        (f64::from(width) * scale).round() as i32,
        (f64::from(height) * scale).round() as i32,
    );
    let (x, y) = (left + (room_w - w) / 2, top + (room_h - h) / 2);
    (x, y, x + w, y + h)
}

fn to_hwnd(window: WindowRef) -> HWND {
    HWND(window.raw() as *mut core::ffi::c_void)
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn a_picture_keeps_its_proportions_and_is_centred() {
        // 1080 × 200 / 1920 = 112.5, rounded up; centred in 200.
        assert_eq!(fit((1920, 1080), (0, 0, 200, 200)), (0, 43, 200, 156));
        // A quarter: 25 × 100, centred across 200.
        assert_eq!(fit((100, 400), (10, 10, 210, 110)), (97, 10, 122, 110));
        // A small window isn't blown up.
        assert_eq!(fit((50, 20), (0, 0, 200, 100)), (75, 40, 125, 60));
        assert_eq!(fit((0, 10), (0, 0, 10, 10)), (0, 0, 0, 0));
    }
}
