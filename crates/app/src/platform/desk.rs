//! The shell's desktop, for Arke's own desktop (`desk.rs`): its view, layout and wallpaper, and
//! the system icons of its items.

pub(crate) use arke_platform::windows::desk::{
    DeskItem, DeskLayout, KeyboardKeeper, Wallpaper, WallpaperFit, client_origin, client_size,
    desk_view, embed, has_keyboard, keep_keyboard, layout, open, take_keyboard,
    translucent_marquee, wallpaper,
};
pub(crate) use arke_platform::windows::icons::file_icon;
