//! The shell's desktop, for Arke's own desktop (`desk.rs`): its view, layout and wallpaper, and
//! the system icons of its items; and what Arke's taskbar needs (`desk/taskbar.rs`): the windows,
//! the pins, the screens, the clock, the network and the sound, Windows' own panels.

pub(crate) use arke_platform::windows::desk::apps::{
    ControlTask, Power, RecentDocument, StartApp, control_tasks, empty_recycle_bin,
    empty_recycle_bin_asking, power, recent_documents, recycle_bin_holds, recycle_bin_looks_full,
    run_program, start_apps,
};
pub(crate) use arke_platform::windows::desk::bar::{
    Edge, Strip, hide_native, hold_native_again, hold_native_hidden, let_native_go,
    native_thickness, remove_strips, restore_native, saved_thickness, wait_for_native_strip_gone,
};
pub(crate) use arke_platform::windows::desk::clock::{
    ClockFace, Month, clock_face, month, read_time_zones, this_month,
};
pub(crate) use arke_platform::windows::desk::drop::{
    LANDING_WAIT, Landing, set_drop_spots, take_landing,
};
pub(crate) use arke_platform::windows::desk::input::{
    InputLanguage, input_languages, input_now, switch_input,
};
pub(crate) use arke_platform::windows::desk::laid::put_back_laid;
pub(crate) use arke_platform::windows::desk::pins::{
    Pin, pin, pin_file, pinnable, pins, pins_stamp, plain_folder_shortcut, shortcut_target, unpin,
};
pub(crate) use arke_platform::windows::desk::previews::{Preview, fit as fit_preview};
pub(crate) use arke_platform::windows::desk::screens::{
    Half, Screen, keep_bar_on_top, place_bar, pointer_on_taskbar, screen_at_pointer,
    screen_of_window, screens, snap,
};
pub(crate) use arke_platform::windows::desk::start_key::{
    StartKey, take_start_key, watch_start_key,
};
pub(crate) use arke_platform::windows::desk::status::{Battery, Medium, Reach, Status, status};
pub(crate) use arke_platform::windows::desk::tasks::{
    AppId, Panel, TaskEvent, TaskWindow, WindowPlace, app_icon, bring_forward, close,
    covers_its_screen, describe, foreground, is_minimized, is_model_id, let_others_forward, listed,
    minimize, open_panel, process_of_window, root_owner, set_buttons, take_foreground, title,
    watch_windows, window_place,
};
pub(crate) use arke_platform::windows::desk::tray::{
    TrayClick, TrayIcon, TrayIconId, announce as announce_tray, click as tray_click, host_tray,
    place_icons, place_tray, step_aside as tray_step_aside,
};
pub(crate) use arke_platform::windows::desk::{
    DeskChange, DeskItem, DeskLayout, ItemKind, KeyboardKeeper, SortBy, ViewState, ViewSwitch,
    Wallpaper, WallpaperFit, client_origin, client_size, delete_items, desk_view,
    desktop_at_cursor, desktop_folder, desktop_folders, desktop_in_front, edit_name, embed,
    fit_into_view, has_keyboard, item_at, keep_keyboard, layout, open, open_as_admin, open_uri,
    open_volume_flyout, open_with_files, place_items, rename, set_icon_size, set_view_switch,
    set_wallpaper, sort_by, take_keyboard, translucent_marquee, view_state, wallpaper, watch,
    windows_10,
};
pub(crate) use arke_platform::windows::icons::{bare_icon, file_icon};

/// Where how Windows' taskbar was is kept while Arke's is shown (`platform::desk::bar`).
pub(crate) fn native_taskbar_state() -> Option<std::path::PathBuf> {
    crate::platform::paths::local_dir().map(|dir| dir.join("native-taskbar.state"))
}

/// Where the windows of Arke's taskbars that keep a strip of their screens are written down (one
/// handle a line), so whatever gives Windows' taskbar back gives their strips back first, even
/// when their process was ended (`desk_host::give_taskbar_back`).
pub(crate) fn taskbar_strips() -> Option<std::path::PathBuf> {
    crate::platform::paths::local_dir().map(|dir| dir.join("taskbar.strips"))
}
