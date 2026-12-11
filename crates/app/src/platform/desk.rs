//! The shell's desktop, for Arke's own desktop (`desk.rs`): its view, layout and wallpaper, and
//! the system icons of its items.

pub(crate) use arke_platform::windows::desk::bar::restore_native;
pub(crate) use arke_platform::windows::desk::{
    DeskChange, DeskItem, DeskLayout, ItemKind, KeyboardKeeper, SortBy, ViewState, ViewSwitch,
    Wallpaper, WallpaperFit, client_origin, client_size, desk_view, desktop_at_cursor,
    desktop_folder, desktop_folders, edit_name, embed, has_keyboard, keep_keyboard, layout, open,
    open_uri, open_with_files, place_items, rename, set_icon_size, set_view_switch, sort_by,
    take_keyboard, translucent_marquee, view_state, wallpaper, watch,
};
pub(crate) use arke_platform::windows::icons::file_icon;

/// Where how Windows' taskbar was is kept while Arke's is shown (`platform::desk::bar`).
pub(crate) fn native_taskbar_state() -> Option<std::path::PathBuf> {
    crate::platform::paths::local_dir().map(|dir| dir.join("native-taskbar.state"))
}
