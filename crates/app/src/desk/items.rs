//! A desktop item as the shell draws it, and what the mouse does on it: the icon, the label under
//! it (white with a soft shadow; two lines, or all of it for the selected item the keyboard is
//! on), the highlight (hover fading out as in the file list, the selection, the keyboard's ring).

use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, Bounds, Context, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, RenderImage,
    Rgba, SharedString, Window, div, img, point, prelude::*, px, size,
};

use super::Desk;
use super::pick::Spot;
use crate::platform::desk::{self as shell_desk, DeskItem, DeskLayout, ItemKind};
use crate::theme;

/// Where the shell draws an icon and its label relative to the item's position in its view, at
/// 100 %, measured against the shell's own desktop on Windows 10 and 11: the position is the
/// icon's left edge, the icon starts this far below it, and the label's line box starts this far
/// below the icon (its first line's ascent then lands where the shell's text does).
const ICON_TOP: f32 = 8.;
const LABEL_GAP: f32 = -1.;
/// The label's line height, as the shell's (12 px Segoe UI on a 16 px line).
const LABEL_LINE: f32 = 16.;
/// How far the item's highlight starts above the icon, and how far it reaches past the label's
/// last line (measured on the shell's desktop: the box starts 3 px below the position and ends
/// 1 px below the text).
const BOX_TOP: f32 = 5.;
const BOX_BOTTOM: f32 = 1.;
/// How far (logical pixels, either way) the pointer may move between the press and the release
/// of a slow second click for it still to rename.
const RENAME_STILL: f32 = 4.;
/// The rename box's room around the name typed (its border and a little space), and how many
/// cells wide it grows at most (a longer name wraps onto more lines, as in Windows).
const RENAME_PAD: f32 = 10.;
const RENAME_CELLS: f32 = 1.3;
/// The icons' size when the shell's view doesn't say (Windows' "Medium icons").
const MEDIUM_ICONS: i32 = 48;
/// The cell of an icon when the shell's view doesn't say: Windows' default spacing at 100 %.
const DEFAULT_CELL: (f32, f32) = (76., 76.);

/// The desktop's measures in logical pixels.
#[derive(Clone, Copy, Debug)]
pub(super) struct Geometry {
    /// Physical pixels per logical one.
    pub(super) scale: f32,
    /// One icon's cell.
    pub(super) cell: (Pixels, Pixels),
    /// The icons' side.
    pub(super) icon: Pixels,
}

impl Geometry {
    pub(super) fn new(layout: &DeskLayout, scale: f32) -> Self {
        let scale = scale.max(0.5);
        let (x, y) = layout.spacing;
        let cell = if x > 0 && y > 0 {
            (px(x as f32 / scale), px(y as f32 / scale))
        } else {
            (px(DEFAULT_CELL.0), px(DEFAULT_CELL.1))
        };
        let side = if layout.icon_size > 0 {
            layout.icon_size
        } else {
            MEDIUM_ICONS
        };
        Self {
            scale,
            cell,
            icon: px(side as f32),
        }
    }

    /// Where the item's icon is drawn: what takes files dropped onto the item (a folder, the
    /// Recycle Bin, a program). Only the icon, not the cell around it: icons are put down next to
    /// such an item all the time, and a drop that close mustn't move files into it.
    pub(super) fn icon_rect(&self, item: &DeskItem) -> Bounds<Pixels> {
        let b = self.bounds(item);
        Bounds {
            origin: point(
                b.origin.x + (b.size.width - self.icon) / 2.,
                b.origin.y + px(BOX_TOP),
            ),
            size: size(self.icon, self.icon),
        }
    }

    /// The item's highlight box: as wide as the cell and centered on the icon (the position is
    /// the icon's left edge), from just above the icon down past a two-line label.
    pub(super) fn bounds(&self, item: &DeskItem) -> Bounds<Pixels> {
        let left = px(item.at.0 as f32 / self.scale) - (self.cell.0 - self.icon) / 2.;
        let top = px(item.at.1 as f32 / self.scale) + px(ICON_TOP - BOX_TOP);
        let height = px(BOX_TOP + LABEL_GAP + 2. * LABEL_LINE + BOX_BOTTOM) + self.icon;
        Bounds {
            origin: point(left, top),
            size: size(self.cell.0, height),
        }
    }

    /// How big `image` is drawn: its pixels one to one on the screen, so an icon or a thumbnail
    /// made at the icon's size stays sharp, and never past the icon's square, its proportions kept.
    /// A page or a photo is not square: given the square's width, the image element would take
    /// its height from the picture's proportions and run into the name below.
    pub(super) fn drawn(&self, image: &RenderImage) -> gpui::Size<Pixels> {
        let pixels = image.size(0);
        let width = (u32::from(pixels.width).max(1) as f32) / self.scale;
        let height = (u32::from(pixels.height).max(1) as f32) / self.scale;
        let side = f32::from(self.icon);
        let fit = (side / width).min(side / height).min(1.);
        size(px(width * fit), px(height * fit))
    }

    /// The icon's center, for the arrow keys.
    pub(super) fn spot(&self, item: &DeskItem) -> Spot {
        let half = f32::from(self.icon) / 2.;
        Spot {
            x: item.at.0 as f32 / self.scale + half,
            y: item.at.1 as f32 / self.scale + ICON_TOP + half,
        }
    }
}

/// Whether an item is selected, and how a selection shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Chosen {
    #[default]
    No,
    /// Selected while the desktop has the keyboard: the shell's blue.
    Focused,
    /// Selected while another window has the keyboard: a light wash.
    Unfocused,
}

/// How an item looks now.
#[derive(Clone, Default)]
pub(super) struct Look {
    /// It is being renamed: the box in place of its label, and the width of the name in it.
    pub(super) rename: Option<(gpui::Entity<crate::text_input::TextInput>, Pixels)>,
    /// What a drag started on it carries.
    pub(super) drag: Option<super::dnd::DraggedDesk>,
    pub(super) chosen: Chosen,
    /// The keyboard is on it, and keys were used: the ring shows.
    pub(super) ring: bool,
    /// The selected item the keyboard is on, with the desktop focused: its whole name shows.
    pub(super) whole_name: bool,
    /// Its hover highlight is fading out: the fade's serial.
    pub(super) fading: Option<u64>,
    /// The Recycle Bin holds something (its full icon).
    pub(super) bin_full: bool,
    /// Drawn as this kind in Prostor's (Windows 11's) look instead of Windows' own icon: a folder
    /// ([`super::own_folders`]), a file of a type Windows draws ([`super::own_types`]). With the
    /// shortcut's arrow: a shortcut to a folder showing the folder's own (older, on Windows 10)
    /// icon, drawn as Prostor's folder.
    pub(super) own_kind: Option<(arke_core::filetype::FileKind, bool)>,
}

/// This PC and the Recycle Bin as Prostor draws them on Windows 10, in Windows 11's look (vectors,
/// sharp at any size).
static THIS_PC: std::sync::LazyLock<std::sync::Arc<gpui::Image>> =
    std::sync::LazyLock::new(|| svg_image(include_bytes!("../../assets/desk/this-pc.svg")));
static BIN_EMPTY: std::sync::LazyLock<std::sync::Arc<gpui::Image>> =
    std::sync::LazyLock::new(|| svg_image(include_bytes!("../../assets/desk/bin-empty.svg")));
static BIN_FULL: std::sync::LazyLock<std::sync::Arc<gpui::Image>> =
    std::sync::LazyLock::new(|| svg_image(include_bytes!("../../assets/desk/bin-full.svg")));

fn svg_image(bytes: &'static [u8]) -> std::sync::Arc<gpui::Image> {
    std::sync::Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Svg,
        bytes.to_vec(),
    ))
}

/// This PC's parsing name.
const THIS_PC_ITEM: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// The picture Prostor draws for `item` on Windows 10 instead of Windows' icon of the older look:
/// This PC and the Recycle Bin (full or empty). `None`: Windows' icon (or a folder, below).
fn own_picture(item: &DeskItem, bin_full: bool) -> Option<std::sync::Arc<gpui::Image>> {
    if !shell_desk::windows_10() {
        return None;
    }
    if item.kind == ItemKind::RecycleBin {
        let bin = if bin_full { &BIN_FULL } else { &BIN_EMPTY };
        return Some(std::sync::Arc::clone(bin));
    }
    item.parsing
        .eq_ignore_ascii_case(THIS_PC_ITEM)
        .then(|| std::sync::Arc::clone(&THIS_PC))
}

/// Whether `item` is a folder Prostor may draw as Windows 11's, on Windows 10 (whose own folder
/// icons are of the older look): not an archive or a shortcut the shell lists as a folder, nor a
/// folder of the shell's. Every item keeps Windows' icon on Windows 11.
pub(super) fn plain_folder(item: &DeskItem) -> bool {
    const NOT_FOLDERS: [&str; 7] = ["zip", "cab", "7z", "rar", "lnk", "url", "library-ms"];
    item.kind == ItemKind::Folder
        && shell_desk::windows_10()
        && !item.parsing.starts_with("::")
        && std::path::Path::new(&item.parsing)
            .extension()
            .and_then(|e| e.to_str())
            .is_none_or(|e| !NOT_FOLDERS.iter().any(|n| e.eq_ignore_ascii_case(n)))
}

/// A file's type on its icon (DOCX, PDF...), so the type reads at a glance (docs/fork/ROADMAP.md):
/// part of the icon, whether the label shows the extension or not, so the desktop looks the same
/// on every PC.
fn type_badge(item: &DeskItem) -> Option<AnyElement> {
    let path = std::path::Path::new(&item.parsing);
    let extension = path.extension()?.to_str()?;
    let color = theme::type_badge(extension)?;
    Some(
        div()
            .absolute()
            .right(px(-4.))
            .bottom(px(1.))
            .px(px(3.))
            .rounded(theme::r_4())
            .bg(color)
            .text_color(theme::type_badge_text())
            .text_size(theme::fs_badge())
            .font_weight(theme::FW_STRONG)
            .line_height(gpui::relative(1.35))
            .child(extension.to_ascii_uppercase())
            .into_any_element(),
    )
}

/// Whether `item` takes files let go on it: folders, programs and the Recycle Bin; not the
/// shell's other own items (This PC, the user's folder, the network), as on Windows' desktop.
fn takes_drops(item: &DeskItem) -> bool {
    item.kind != ItemKind::Other
        && (item.kind == ItemKind::RecycleBin || !item.parsing.starts_with("::"))
}

impl Desk {
    /// One item, at its place, with its mouse handling.
    #[expect(
        clippy::too_many_lines,
        reason = "one item: its box, icon, name, tip, and the pointer's and drops' handlers"
    )]
    pub(super) fn item_view(
        ix: usize,
        item: &DeskItem,
        image: Option<Arc<RenderImage>>,
        geometry: Geometry,
        look: Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bounds = geometry.bounds(item);
        let icon_rect = geometry.icon_rect(item);
        let group = SharedString::from(format!("desk-item-{ix}"));
        let name = item.parsing.clone();
        let kind = item.kind;
        let takes_drops = takes_drops(item);
        let drop_name = name.clone();
        let (down_name, up_name, right_name, hover_name) =
            (name.clone(), name.clone(), name.clone(), name);
        div()
            .id(("desk-item", ix))
            .group(group.clone())
            .tooltip(item_tooltip(item))
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(BOX_TOP))
            .pb(px(BOX_BOTTOM))
            .rounded(theme::r_4())
            .border_1()
            .border_color(match look.chosen {
                _ if look.ring => theme::desk_keyboard_ring(),
                Chosen::No => theme::clear(),
                Chosen::Focused => theme::desk_selected_edge(true),
                Chosen::Unfocused => theme::desk_selected_edge(false),
            })
            .when(look.chosen != Chosen::No, |d| {
                d.bg(theme::desk_selected(look.chosen == Chosen::Focused))
            })
            .child(hover_layer(&group, look.fading))
            .child(
                div()
                    .relative()
                    .size(geometry.icon)
                    .flex_none()
                    .flex()
                    .items_end()
                    .justify_center()
                    .map(|d| {
                        if let Some(picture) = own_picture(item, look.bin_full) {
                            d.child(img(picture).size(geometry.icon).flex_none())
                        } else if let Some((kind, link)) = look.own_kind {
                            let icon =
                                crate::explorer::kind_icon(kind, geometry.icon).into_any_element();
                            d.child(if link {
                                crate::explorer::with_link_badge(icon, geometry.icon)
                            } else {
                                icon
                            })
                        } else {
                            d.children(image.map(|image| {
                                let drawn = geometry.drawn(&image);
                                img(image).w(drawn.width).h(drawn.height).flex_none()
                            }))
                        }
                    })
                    .children(type_badge(item)),
            )
            .child(label_block(item, &look, bounds, geometry.icon))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.press_item(&down_name, event, window, cx);
                    cx.stop_propagation();
                }),
            )
            .when_some(look.drag.clone(), |d, drag| {
                d.on_drag(drag, |dragged, _, _, cx| {
                    let preview = Self::drag_preview(dragged);
                    cx.new(|_| preview)
                })
            })
            // A folder, the Recycle Bin or a program lights while what it would take is over it.
            .when(takes_drops, |d| {
                d.drag_over::<super::dnd::DraggedDesk>(move |s, _, window, _| {
                    // Lit only while the drop would go in: over the icon (`Geometry::icon_rect`).
                    if icon_rect.contains(&window.mouse_position()) {
                        s.bg(theme::desk_selected(true))
                    } else {
                        s
                    }
                })
            })
            .on_drop(cx.listener(move |this, dragged: &super::dnd::DraggedDesk, window, cx| {
                let (at, copy) = (window.mouse_position(), window.modifiers().control);
                // Beside the icon, not on it, or on an item that takes no files: put down there,
                // as on the empty desktop.
                let kind = if takes_drops && icon_rect.contains(&at) {
                    kind
                } else {
                    ItemKind::Other
                };
                this.drop_on_item(dragged, &drop_name, kind, at, copy, cx);
                cx.stop_propagation();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    this.release_item(&up_name, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.right_press_item(&right_name, event, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.hover_item(&hover_name, *hovered);
                if !*hovered {
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    /// Left press on an item: double-click opens; Ctrl flips it; Shift extends to it; a press on
    /// a selected item keeps the selection (it may be dragged) until the release.
    fn press_item(
        &mut self,
        name: &str,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(cx);
        if self.renaming.as_ref().is_some_and(|r| r.parsing == name) {
            return;
        }
        // A second press, sooner or not, ends the wait for a rename.
        self.rename_wait = None;
        let m = event.modifiers;
        // Windows' list (the desktop is one) as it is: a press with no key held on an item
        // selected already, whatever else is, arms the rename; the label is looked at where the
        // button comes up (`release_item`). Not whether the desktop had the keyboard: the shell's
        // window it lies in takes the keyboard back on a press now and then, and a slow second
        // click renamed one time in two (Artur).
        self.rename_press = (event.click_count == 1
            && !(m.control || m.shift || m.alt || m.platform)
            && self.renaming.is_none()
            && self.pick.is_selected(name))
        .then(|| name.to_owned());
        self.commit_rename(window, cx);
        self.take_keyboard(window, cx);
        self.keys_used = false;
        self.press_at = Some(event.position);
        let order: Vec<&str> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.as_str())
            .collect();
        if event.click_count >= 2 && !m.control && !m.shift {
            if !self.pick.is_selected(name) {
                self.pick.select_only(name);
            }
            self.open_selected(cx);
        } else if m.control && m.shift {
            self.pick.extend(&order, name, true);
        } else if m.control {
            self.pick.toggle(name);
        } else if m.shift {
            self.pick.extend(&order, name, false);
        } else if self.pick.is_selected(name) {
            self.release_selects = Some(name.to_owned());
        } else {
            self.pick.select_only(name);
        }
        cx.notify();
    }

    /// Left release on an item pressed while selected: now it alone is. A press on the name of
    /// the item that alone was selected, let go where it was pressed, renames it unless a second
    /// click comes within the double-click time (File Explorer's slow second click).
    fn release_item(
        &mut self,
        name: &str,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.release_selects.take().is_some_and(|n| n == name) {
            self.pick.select_only(name);
            cx.notify();
        }
        let still = self.press_at.is_some_and(|at| {
            let moved = at - event.position;
            moved.x.abs() <= px(RENAME_STILL) && moved.y.abs() <= px(RENAME_STILL)
        });
        if self.rename_press.take().is_none_or(|n| n != name) {
            return;
        }
        if !still {
            log::info!("desktop: slow click: moved between press and release (no rename)");
            return;
        }
        if !self.on_name(name, event.position, window) {
            log::info!("desktop: slow click: let go on the icon, not the name (no rename)");
            return;
        }
        // Then the double-click time, Windows' own (Mouse settings): a second click within it is
        // a double click and opens the item instead.
        let name = name.to_owned();
        let wait = crate::platform::sys::double_click_time();
        self.rename_wait = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.rename_wait = None;
                let selected = this.pick.len() == 1 && this.pick.is_selected(&name);
                let front = shell_desk::desktop_in_front();
                if this.renaming.is_none() && !cx.has_active_drag() && selected && front {
                    // As Windows' list takes the focus on the press: the box gets the keys.
                    this.take_keyboard(window, cx);
                    this.start_rename(&name, window, cx);
                } else {
                    log::info!(
                        "desktop: slow click: no rename (renaming {}, dragging {}, selected \
                         alone {selected}, desktop in front {front})",
                        this.renaming.is_some(),
                        cx.has_active_drag()
                    );
                }
            });
        }));
    }

    /// Whether `at` is on `name`'s label, below its icon: a slow second click there renames, as
    /// on Windows' desktop (on the icon it doesn't).
    fn on_name(&self, name: &str, at: gpui::Point<Pixels>, window: &Window) -> bool {
        let geometry = Geometry::new(&self.layout, window.scale_factor());
        self.layout
            .items
            .iter()
            .find(|i| i.parsing == name)
            .is_some_and(|item| {
                let icon = geometry.icon_rect(item);
                at.y >= icon.origin.y + icon.size.height && geometry.bounds(item).contains(&at)
            })
    }

    /// Right press on an item: it is selected unless it already is (the menu acts on the
    /// selection).
    fn right_press_item(
        &mut self,
        name: &str,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rename_wait = None;
        self.commit_rename(window, cx);
        self.take_keyboard(window, cx);
        if !self.pick.is_selected(name) {
            self.pick.select_only(name);
        }
        let order: Vec<&str> = self
            .layout
            .items
            .iter()
            .map(|i| i.parsing.as_str())
            .collect();
        let chosen: Vec<String> = self
            .pick
            .in_order(&order)
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.open_menu(
            super::menu::Target::Items(chosen),
            event.position,
            event.modifiers.shift,
            window,
            cx,
        );
    }

    /// The pointer came onto or left an item: leaving, its highlight fades out (as in the file
    /// list, `crate::motion::HOVER_FADE`); coming back, it lights at once.
    fn hover_item(&mut self, name: &str, hovered: bool) {
        let now = Instant::now();
        self.hover_trail.retain(|(item, _, left)| {
            item != name && now.duration_since(*left) < crate::motion::HOVER_FADE
        });
        if !hovered {
            self.hover_serial = self.hover_serial.wrapping_add(1);
            self.hover_trail
                .push((name.to_owned(), self.hover_serial, now));
        }
    }

    /// The serial of `name`'s hover fade while it still runs.
    pub(super) fn hover_fade(&self, name: &str) -> Option<u64> {
        self.hover_trail
            .iter()
            .rev()
            .find(|(item, _, left)| item == name && left.elapsed() < crate::motion::HOVER_FADE)
            .map(|(_, serial, _)| *serial)
    }
}

/// The label under an item's icon, white with a soft shadow (two lines and an ellipsis unless its
/// whole name shows), or the rename box in its place.
fn label_block(item: &DeskItem, look: &Look, cell: Bounds<Pixels>, icon: Pixels) -> AnyElement {
    if let Some((input, typed)) = look.rename.clone() {
        // As Windows' box: as wide as the name in it (no narrower than the icon, a little wider
        // than the cell at most, the rest on more lines), centered under the icon, kept on the
        // screen at its left edge.
        let width = (typed + px(RENAME_PAD))
            .max(icon + px(RENAME_PAD))
            .min(cell.size.width * RENAME_CELLS);
        let left = ((cell.size.width - width) / 2.).max(-cell.origin.x);
        return div()
            .absolute()
            .top(px(BOX_TOP + LABEL_GAP) + icon)
            .left(left)
            .w(width)
            .px(px(3.))
            .bg(theme::paper())
            .border_1()
            .border_color(theme::signal())
            .text_size(theme::fs_12())
            .line_height(px(LABEL_LINE))
            .text_color(theme::text())
            .child(input)
            .into_any_element();
    }
    let whole = look.whole_name;
    let label = |color: Rgba| {
        div()
            .w_full()
            .text_size(theme::fs_12())
            .line_height(px(LABEL_LINE))
            .text_center()
            .when(!whole, |d| d.line_clamp(2).text_ellipsis())
            .text_color(color)
            .child(item.name.clone())
    };
    div()
        .mt(px(LABEL_GAP))
        .w_full()
        .relative()
        .child(
            div()
                .absolute()
                .top(px(1.))
                .left(px(1.))
                .w_full()
                .child(label(theme::desk_label_shadow())),
        )
        .child(label(theme::desk_label()))
        .into_any_element()
}

/// An item's hover highlight, laid over its selection: lit while the pointer is on the item
/// (`group`), fading out over [`crate::motion::HOVER_FADE`] once it left (`fading`).
fn hover_layer(group: &SharedString, fading: Option<u64>) -> AnyElement {
    use gpui::AnimationExt as _;
    let (fill, edge) = (theme::desk_hover(), theme::desk_hover_edge());
    let layer = div()
        .absolute()
        .top(px(-1.))
        .bottom(px(-1.))
        .left(px(-1.))
        .right(px(-1.))
        .rounded(theme::r_4())
        .border_1()
        .border_color(theme::clear())
        .group_hover(group.clone(), move |s| s.bg(fill).border_color(edge));
    match fading {
        Some(serial) => layer
            .with_animation(
                ("desk-hover-fade", usize::try_from(serial).unwrap_or(0)),
                gpui::Animation::new(crate::motion::HOVER_FADE),
                move |el, t| {
                    if t < 1. {
                        crate::motion::note_frame();
                    }
                    el.bg(theme::blend(fill, Rgba { a: 0., ..fill }, t))
                        .border_color(theme::blend(edge, Rgba { a: 0., ..edge }, t))
                },
            )
            .into_any_element(),
        None => layer.into_any_element(),
    }
}

/// What Windows' desktop says of an item the pointer rests on (its type, size and date), read
/// when the tip opens.
fn item_tooltip(
    item: &DeskItem,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + use<> {
    let (name, parsing) = (item.name.clone(), item.parsing.clone());
    move |window, cx| {
        let tip = crate::workspace::tooltip(item_tip(&name, &parsing))(window, cx);
        // A window opened over the desktop, or the pointer going to the taskbar, doesn't tell the
        // desktop the pointer left, and the tip stayed: it goes once the pointer is over another
        // window. Looked at for as long as the tip is shown (it was half a minute, and a tip
        // shown longer stayed over the taskbar).
        let shown = tip.downgrade();
        window
            .spawn(cx, async move |cx| {
                while shown.upgrade().is_some() {
                    cx.background_executor().timer(TIP_WATCH).await;
                    if !shell_desk::desktop_at_cursor() {
                        // A move off the window: GPUI takes tips (and hovers) down on a move,
                        // not on the pointer leaving.
                        let _ = cx.update(|window, cx| {
                            let away = gpui::MouseMoveEvent {
                                position: gpui::point(px(-1.), px(-1.)),
                                pressed_button: None,
                                modifiers: window.modifiers(),
                            };
                            let _ = window.dispatch_event(gpui::PlatformInput::MouseMove(away), cx);
                        });
                        break;
                    }
                }
            })
            .detach();
        tip
    }
}

/// How often a shown tip looks whether the pointer is still over the desktop.
const TIP_WATCH: std::time::Duration = std::time::Duration::from_millis(300);

/// The tip of the desktop's item `name` (shell parsing name `parsing`), as Windows' desktop shows
/// it: the type, the size of a file and when it was changed; a shell item (This PC, the Recycle
/// Bin) its name alone. Read as the tip opens, not on every frame.
fn item_tip(name: &str, parsing: &str) -> String {
    use crate::shell::Shell as _;
    let path = std::path::Path::new(parsing);
    let Some(meta) = (!parsing.starts_with("::"))
        .then(|| std::fs::metadata(path).ok())
        .flatten()
    else {
        return name.to_owned();
    };
    let kind = if meta.is_dir() {
        arke_core::EntryKind::Dir
    } else {
        arke_core::EntryKind::File
    };
    let file_name = path
        .file_name()
        .map_or_else(|| name.to_owned(), |n| n.to_string_lossy().into_owned());
    let entry = arke_core::Entry::new(file_name, kind, meta.len(), meta.modified().ok(), 0);
    let mut lines = vec![format!(
        "{}: {}",
        rust_i18n::t!("col.type"),
        arke_core::format::type_label(&entry)
    )];
    if meta.is_file() {
        lines.push(format!(
            "{}: {}",
            rust_i18n::t!("col.size"),
            arke_core::format::format_size(meta.len())
        ));
    }
    if let Ok(modified) = meta.modified() {
        lines.push(format!(
            "{}: {}",
            rust_i18n::t!("col.modified"),
            crate::platform::SystemShell.format_time(modified)
        ));
    }
    lines.join("\n")
}
