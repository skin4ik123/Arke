//! Windows 11's folder and document, drawn for one size in pixels, so Prostor shows them alike
//! on Windows 10 and 11 (and on 10 instead of its older ones).
//!
//! The folder comes in two parts, its back (the amber tab at the top left, a darker rim of it along
//! the top) and its front (yellow, lit along its top edge), so pictures can sit between them. The
//! document is a white sheet with its top right corner folded, with lines of text for a text file.
//!
//! Each is drawn for the physical pixels it covers, never scaled: straight edges fall on whole
//! pixels and the round ones are smoothed (16 samples a pixel), as crisp as Windows' own.

use crate::thumbs::Thumbnail;

/// One of the drawings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Art {
    /// The folder's back: the tab and the rim above the front.
    FolderBack,
    /// The folder's front, over the back.
    FolderFront,
    /// A document: the white sheet.
    Page,
    /// A text document: the sheet with lines of text.
    TextPage,
}

impl Art {
    /// The drawing in a `side` pixels square (at least 8), straight RGBA.
    #[must_use]
    pub fn draw(self, side: u32) -> Thumbnail {
        let side = side.max(8);
        let s = side as f32;
        match self {
            Self::FolderBack => {
                let folder = Folder::new(s);
                paint(side, |x, y| {
                    folder
                        .in_back(x, y)
                        .then(|| mix(BACK.0, BACK.1, folder.down_back(y)))
                })
            }
            Self::FolderFront => {
                let folder = Folder::new(s);
                paint(side, |x, y| folder.front_at(x, y))
            }
            Self::Page | Self::TextPage => {
                let page = Sheet::new(s, self == Self::TextPage);
                paint(side, |x, y| page.at(x, y))
            }
        }
    }
}

/// Samples a pixel is split into, each way.
const SAMPLES: u32 = 4;

/// The folder's back colour at its top and its bottom (red, green, blue).
const BACK: ([f32; 3], [f32; 3]) = ([238., 166., 56.], [224., 146., 44.]);

/// The folder's front colour at its top and its bottom.
const FRONT: ([f32; 3], [f32; 3]) = ([255., 216., 108.], [250., 197., 74.]);

/// The front's lit top edge, and how much of it the edge's pixels take.
const LIT: [f32; 3] = [255., 236., 172.];
const LIT_SHARE: f32 = 0.65;

/// The sheet: its paper at the top and the bottom, its edge, its folded corner and its lines.
const PAPER: ([f32; 3], [f32; 3]) = ([255., 255., 255.], [246., 247., 249.]);
const EDGE: [f32; 3] = [150., 156., 166.];
const FOLD: [f32; 3] = [222., 227., 234.];
const LINE: [f32; 3] = [122., 132., 146.];

/// Draws `side` × `side` pixels, `at` giving the colour at a point (in pixels from the top left)
/// or `None` where nothing is.
fn paint(side: u32, at: impl Fn(f32, f32) -> Option<[f32; 3]>) -> Thumbnail {
    let mut rgba = Vec::with_capacity((side * side * 4) as usize);
    let step = 1. / SAMPLES as f32;
    for py in 0..side {
        for px in 0..side {
            let mut sum = [0f32; 3];
            let mut hits = 0u32;
            for sy in 0..SAMPLES {
                let y = (sy as f32 + 0.5).mul_add(step, py as f32);
                for sx in 0..SAMPLES {
                    let x = (sx as f32 + 0.5).mul_add(step, px as f32);
                    if let Some(colour) = at(x, y) {
                        hits += 1;
                        for (total, c) in sum.iter_mut().zip(colour) {
                            *total += c;
                        }
                    }
                }
            }
            if hits == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let n = hits as f32;
            rgba.extend(sum.map(|c| (c / n).round().clamp(0., 255.) as u8));
            rgba.push((255 * hits / (SAMPLES * SAMPLES)) as u8);
        }
    }
    Thumbnail {
        width: side,
        height: side,
        rgba,
    }
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0., 1.);
    [0, 1, 2].map(|i| (b[i] - a[i]).mul_add(t, a[i]))
}

/// Whether `(x, y)` is inside the circle of radius `r` around `(cx, cy)`.
fn in_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> bool {
    (x - cx).hypot(y - cy) <= r
}

/// The folder's outline, in pixels of the square it is drawn in.
struct Folder {
    left: f32,
    right: f32,
    /// The tab's top.
    tab_top: f32,
    /// Where the tab's top starts falling to the rim, and where it reaches it.
    tab_end: f32,
    slope_end: f32,
    /// The back's top right of the tab: a rim of it shows above the front.
    rim: f32,
    front_top: f32,
    bottom: f32,
    /// Radius of the top corners, and of the bottom ones.
    top_r: f32,
    bottom_r: f32,
}

impl Folder {
    fn new(side: f32) -> Self {
        // The straight edges on whole pixels.
        let at = |share: f32| (share * side).round();
        let left = at(0.03);
        let tab_top = at(0.12);
        let rim = at(0.23).max(tab_top + 1.);
        Self {
            left,
            right: side - left,
            tab_top,
            tab_end: 0.33 * side,
            slope_end: 0.41 * side,
            rim,
            front_top: at(0.25).max(rim + 1.),
            bottom: at(0.91),
            top_r: (0.04 * side).max(1.),
            bottom_r: (0.055 * side).max(1.),
        }
    }

    /// The back's top at `x`: the tab's, falling smoothly to the rim's.
    fn back_top(&self, x: f32) -> f32 {
        if x <= self.tab_end {
            self.tab_top
        } else if x >= self.slope_end {
            self.rim
        } else {
            let t = (x - self.tab_end) / (self.slope_end - self.tab_end);
            let eased = (1. - (t * std::f32::consts::PI).cos()) / 2.;
            (self.rim - self.tab_top).mul_add(eased, self.tab_top)
        }
    }

    /// How far down the back `y` is, 0 at the tab's top, 1 at the bottom.
    fn down_back(&self, y: f32) -> f32 {
        (y - self.tab_top) / (self.bottom - self.tab_top)
    }

    fn in_back(&self, x: f32, y: f32) -> bool {
        x >= self.left
            && x <= self.right
            && y >= self.back_top(x)
            && y <= self.bottom
            && self.off_corners(x, y, (self.tab_top, self.rim))
    }

    fn in_front(&self, x: f32, y: f32) -> bool {
        x >= self.left
            && x <= self.right
            && y >= self.front_top
            && y <= self.bottom
            && self.off_corners(x, y, (self.front_top, self.front_top))
    }

    /// The front's colour at `(x, y)`, lit along its top edge.
    fn front_at(&self, x: f32, y: f32) -> Option<[f32; 3]> {
        if !self.in_front(x, y) {
            return None;
        }
        let down = (y - self.front_top) / (self.bottom - self.front_top);
        let plain = mix(FRONT.0, FRONT.1, down);
        Some(if y - self.front_top < 1. {
            mix(plain, LIT, LIT_SHARE)
        } else {
            plain
        })
    }

    /// Whether `(x, y)`, inside the folder's box, is off its rounded corners: the top left one at
    /// `tops.0`, the top right one at `tops.1`, the bottom ones at the bottom.
    fn off_corners(&self, x: f32, y: f32, tops: (f32, f32)) -> bool {
        let (top_r, bottom_r) = (self.top_r, self.bottom_r);
        if x < self.left + top_r && y < tops.0 + top_r {
            return in_circle(x, y, self.left + top_r, tops.0 + top_r, top_r);
        }
        if x > self.right - top_r && y < tops.1 + top_r {
            return in_circle(x, y, self.right - top_r, tops.1 + top_r, top_r);
        }
        if y > self.bottom - bottom_r {
            if x < self.left + bottom_r {
                return in_circle(x, y, self.left + bottom_r, self.bottom - bottom_r, bottom_r);
            }
            if x > self.right - bottom_r {
                return in_circle(
                    x,
                    y,
                    self.right - bottom_r,
                    self.bottom - bottom_r,
                    bottom_r,
                );
            }
        }
        true
    }
}

/// The document's outline, in pixels of the square it is drawn in.
struct Sheet {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    /// The folded corner's side.
    fold: f32,
    /// The edge's width: a pixel a 48 pixel icon.
    edge: f32,
    radius: f32,
    /// The lines of text: their tops, their height, and where they start and end.
    lines: Vec<f32>,
    line_h: f32,
    line_left: f32,
    line_right: f32,
}

impl Sheet {
    fn new(side: f32, text: bool) -> Self {
        let at = |share: f32| (share * side).round();
        let left = at(0.17);
        let right = side - left;
        let top = at(0.06);
        let bottom = at(0.94);
        let edge = (side / 48.).round().max(1.);
        let line_h = edge;
        let first = at(0.36);
        let gap = at(0.1).max(line_h + 1.);
        let mut lines = Vec::new();
        if text {
            let mut y = first;
            while y + line_h <= bottom - at(0.12) {
                lines.push(y);
                y += gap;
            }
        }
        let margin = at(0.1).max(edge + 1.);
        Self {
            left,
            right,
            top,
            bottom,
            fold: at(0.22),
            edge,
            radius: (0.04 * side).max(1.),
            lines,
            line_h,
            line_left: left + margin,
            line_right: right - margin,
        }
    }

    /// How far beyond the folded corner's diagonal `(x, y)` is (positive: cut away).
    fn past_fold(&self, x: f32, y: f32) -> f32 {
        ((x - (self.right - self.fold)) - (y - self.top)) / std::f32::consts::SQRT_2
    }

    /// Whether `(x, y)` is inside the sheet drawn `inset` pixels in from its outline.
    fn inside(&self, x: f32, y: f32, inset: f32) -> bool {
        let (left, right) = (self.left + inset, self.right - inset);
        let (top, bottom) = (self.top + inset, self.bottom - inset);
        if x < left || x > right || y < top || y > bottom || self.past_fold(x, y) > -inset {
            return false;
        }
        let r = (self.radius - inset).max(0.);
        if y > bottom - r {
            if x < left + r {
                return in_circle(x, y, left + r, bottom - r, r);
            }
            if x > right - r {
                return in_circle(x, y, right - r, bottom - r, r);
            }
        }
        if x < left + r && y < top + r {
            return in_circle(x, y, left + r, top + r, r);
        }
        true
    }

    fn at(&self, x: f32, y: f32) -> Option<[f32; 3]> {
        if !self.inside(x, y, 0.) {
            return None;
        }
        // The folded flap: the corner's triangle under the diagonal, edged on its two inner sides.
        let corner_left = self.right - self.fold;
        let corner_bottom = self.top + self.fold;
        if x >= corner_left && y <= corner_bottom {
            let on_edge = x < corner_left + self.edge
                || y > corner_bottom - self.edge
                || self.past_fold(x, y) > -self.edge;
            return Some(if on_edge { EDGE } else { FOLD });
        }
        if !self.inside(x, y, self.edge) {
            return Some(EDGE);
        }
        let on_line = x >= self.line_left
            && self.lines.iter().enumerate().any(|(i, &top)| {
                // The last line shorter, as a paragraph ends.
                let end = if i + 1 == self.lines.len() {
                    (self.line_right - self.line_left).mul_add(0.6, self.line_left)
                } else {
                    self.line_right
                };
                y >= top && y < top + self.line_h && x < end
            });
        if on_line {
            return Some(LINE);
        }
        Some(mix(
            PAPER.0,
            PAPER.1,
            (y - self.top) / (self.bottom - self.top),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &Thumbnail, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * t.width + x) * 4) as usize;
        [t.rgba[i], t.rgba[i + 1], t.rgba[i + 2], t.rgba[i + 3]]
    }

    const ALL: [Art; 4] = [Art::FolderBack, Art::FolderFront, Art::Page, Art::TextPage];

    #[test]
    fn a_square_of_the_size_asked() {
        for art in ALL {
            for side in [16, 24, 48, 60, 96] {
                let t = art.draw(side);
                assert_eq!((t.width, t.height), (side, side));
                assert_eq!(t.rgba.len(), (side * side * 4) as usize);
            }
        }
    }

    #[test]
    fn the_folder_front_is_solid_yellow_and_its_corners_clear() {
        let front = Art::FolderFront.draw(48);
        assert_eq!(at(&front, 0, 0)[3], 0, "outside the folder");
        assert_eq!(at(&front, 47, 47)[3], 0, "below it");
        let middle = at(&front, 24, 30);
        assert_eq!(middle[3], 255);
        assert!(
            middle[0] > 240 && middle[1] > 190 && middle[2] < 120,
            "{middle:?}"
        );
    }

    #[test]
    fn the_tab_is_the_back_darker_than_the_front() {
        let back = Art::FolderBack.draw(48);
        let front = Art::FolderFront.draw(48);
        let tab = at(&back, 8, 8);
        assert_eq!(tab[3], 255);
        assert_eq!(at(&front, 8, 8)[3], 0, "the front starts below the tab");
        assert!(tab[1] < at(&front, 8, 30)[1], "darker");
        // Right of the tab, above the rim: clear.
        assert_eq!(at(&back, 40, 7)[3], 0);
    }

    #[test]
    fn straight_edges_fall_on_whole_pixels() {
        let front = Art::FolderFront.draw(48);
        let folder = Folder::new(48.);
        let top = folder.front_top as u32;
        let left = folder.left as u32;
        assert_eq!(at(&front, 40, top)[3], 255);
        assert_eq!(at(&front, left, 30)[3], 255);
        assert_eq!(at(&front, left - 1, 30)[3], 0);
        assert_eq!(at(&front, 24, folder.bottom as u32)[3], 0);
    }

    #[test]
    fn the_folder_fills_most_of_its_square() {
        let front = Art::FolderFront.draw(48);
        let solid = front.rgba.chunks(4).filter(|p| p[3] == 255).count();
        assert!(solid > 48 * 48 * 55 / 100, "{solid}");
    }

    #[test]
    fn the_sheet_is_white_edged_with_its_corner_folded() {
        let page = Art::Page.draw(48);
        let sheet = Sheet::new(48., false);
        let middle = at(&page, 24, 30);
        assert_eq!(middle[3], 255);
        assert!(middle[..3].iter().all(|&c| c > 240), "{middle:?}");
        // The edge on the left, darker.
        let edge = at(&page, sheet.left as u32, 30);
        assert!(edge[0] < 200, "{edge:?}");
        // The cut corner is clear, the flap under it drawn.
        assert_eq!(at(&page, sheet.right as u32 - 1, sheet.top as u32)[3], 0);
        let flap = at(
            &page,
            (sheet.right - sheet.fold) as u32 + 2,
            (sheet.top + sheet.fold) as u32 - 3,
        );
        assert_eq!(flap[3], 255);
    }

    #[test]
    fn a_text_page_has_lines_a_plain_one_none() {
        let sheet = Sheet::new(48., true);
        assert!(sheet.lines.len() >= 4, "{:?}", sheet.lines);
        let y = sheet.lines[0] as u32;
        let x = sheet.line_left as u32 + 2;
        assert!(at(&Art::TextPage.draw(48), x, y)[0] < 160, "a line");
        assert!(at(&Art::Page.draw(48), x, y)[0] > 240, "paper");
    }
}
