//! The taskbar's buttons: one per app, as Windows groups them. The pinned programs come first, in
//! the order Windows keeps them, each with its windows; then the other apps, in the order their
//! first window came.

use std::path::{Path, PathBuf};

use crate::platform::desk::{AppId, Pin, TaskWindow, TrayIconId};
use crate::platform::types::WindowRef;

/// What a button stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum GroupKey {
    /// A pinned program (its shortcut).
    Pin(PathBuf),
    /// An app with windows, not pinned.
    App(AppId),
    /// A window whose app couldn't be read: a button of its own.
    Lone(WindowRef),
    /// A notification area icon (its tip shows over it, as a button's windows do).
    Tray(TrayIconId),
    /// One of the bar's own tools with its words left off (a column of buttons): its tip.
    Tool(&'static str),
}

/// A button: a pinned program, or an app with windows, or both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Group {
    pub(super) key: GroupKey,
    /// The pin, by its place in the pins.
    pub(super) pin: Option<usize>,
    /// Its windows, by their place in the windows, in the order they came.
    pub(super) windows: Vec<usize>,
}

/// File Explorer's AppUserModelID, which Windows' pin of it carries.
const FILE_EXPLORER_ID: &str = "Microsoft.Windows.Explorer";

/// Whether `pin` is Windows' pin of File Explorer: by its id, or, carrying none, by its program.
pub(super) fn is_file_explorer(pin: &Pin) -> bool {
    match pin.model_id.as_deref() {
        Some(id) => id.eq_ignore_ascii_case(FILE_EXPLORER_ID),
        None => pin
            .target
            .as_deref()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe")),
    }
}

/// The buttons for `pins` and `windows` (in the order the windows came). With `ours_for_explorer`
/// (folders and File Explorer open in Prostor) the File Explorer pin takes Prostor's windows.
pub(super) fn groups(pins: &[Pin], windows: &[TaskWindow], ours_for_explorer: bool) -> Vec<Group> {
    let mut groups: Vec<Group> = pins
        .iter()
        .enumerate()
        .map(|(ix, pin)| Group {
            key: GroupKey::Pin(pin.link.clone()),
            pin: Some(ix),
            windows: Vec::new(),
        })
        .collect();
    for (wix, window) in windows.iter().enumerate() {
        let pin = pins.iter().position(|pin| {
            pin_matches(pin, window) || (ours_for_explorer && is_file_explorer(pin) && ours(window))
        });
        let key = match (pin, &window.app) {
            (Some(ix), _) => GroupKey::Pin(pins[ix].link.clone()),
            (None, Some(app)) => GroupKey::App(app.clone()),
            (None, None) => GroupKey::Lone(window.window),
        };
        match groups.iter_mut().find(|g| g.key == key) {
            Some(group) => group.windows.push(wix),
            None => groups.push(Group {
                key,
                pin,
                windows: vec![wix],
            }),
        }
    }
    groups
}

/// A button's name in the order the user gave the buttons by dragging them
/// ([`ordered`]): a pin by its shortcut's file name, an app by its id or program; `None` for a
/// button of a lone window (or one of the bar's own), which keeps its place.
pub(super) fn order_key(key: &GroupKey) -> Option<String> {
    match key {
        GroupKey::Pin(link) => link
            .file_name()
            .map(|name| format!("pin:{}", name.to_string_lossy().to_lowercase())),
        GroupKey::App(AppId::Model(id)) => Some(format!("app:{}", id.to_lowercase())),
        GroupKey::App(AppId::Program(program)) => {
            Some(format!("exe:{}", program.to_string_lossy().to_lowercase()))
        }
        GroupKey::Lone(_) | GroupKey::Tray(_) | GroupKey::Tool(_) => None,
    }
}

/// `groups` in the order the user dragged the buttons into (`order`, [`order_key`]s): the ones
/// it names first, in its order; the others after them as they came (a new pin, an app started
/// since), as Windows adds them at the end.
pub(super) fn ordered(mut groups: Vec<Group>, order: &[String]) -> Vec<Group> {
    if order.is_empty() {
        return groups;
    }
    let rank = |ix: usize, group: &Group| {
        order_key(&group.key)
            .and_then(|key| order.iter().position(|o| *o == key))
            .unwrap_or(order.len() + ix)
    };
    let mut ranked: Vec<(usize, Group)> = groups
        .drain(..)
        .enumerate()
        .map(|(ix, group)| (rank(ix, &group), group))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, group)| group).collect()
}

/// The order after the button `from` was dragged onto `to`, among `shown` (the buttons' keys as
/// they stand): it takes `to`'s place, the ones between shifting toward where it was, as on
/// Windows' taskbar. Keys of `before` (the order kept) not shown now follow, so an app closed
/// for now keeps its place for later. `None` when either isn't shown or they are one.
pub(super) fn moved(
    shown: &[String],
    before: &[String],
    from: &str,
    to: &str,
) -> Option<Vec<String>> {
    if from == to {
        return None;
    }
    let mut keys = shown.to_vec();
    let at = keys.iter().position(|k| k == from)?;
    let target = keys.iter().position(|k| k == to)?;
    let key = keys.remove(at);
    keys.insert(target, key);
    keys.extend(before.iter().filter(|k| !shown.contains(k)).cloned());
    Some(keys)
}

/// Whether `window` is one of Prostor's.
fn ours(window: &TaskWindow) -> bool {
    matches!(&window.app, Some(AppId::Model(id)) if id.eq_ignore_ascii_case(arke_core::product::APP_ID))
}

/// Whether `window` belongs to `pin`: the same AppUserModelID, or, where either has none, the
/// same program.
fn pin_matches(pin: &Pin, window: &TaskWindow) -> bool {
    let window_id = match &window.app {
        Some(AppId::Model(id)) => Some(id.as_str()),
        _ => None,
    };
    match (pin.model_id.as_deref(), window_id) {
        (Some(pin_id), Some(id)) => pin_id.eq_ignore_ascii_case(id),
        _ => match (&pin.target, &window.program) {
            (Some(target), Some(program)) => arke_core::path::same(target, program),
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dragged right onto C, A takes C's place and C shifts left; dragged left onto B, D takes
    /// B's place; a kept app not shown keeps its place after the shown ones.
    #[test]
    fn a_dragged_button_takes_the_place_it_is_dropped_on() {
        let shown: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        assert_eq!(moved(&shown, &[], "a", "c").unwrap(), ["b", "c", "a", "d"]);
        assert_eq!(moved(&shown, &[], "d", "b").unwrap(), ["a", "d", "b", "c"]);
        assert_eq!(moved(&shown, &[], "a", "a"), None);
        assert_eq!(moved(&shown, &[], "x", "a"), None);
        let before: Vec<String> = ["closed", "a"].map(String::from).to_vec();
        assert_eq!(
            moved(&shown, &before, "b", "a").unwrap(),
            ["b", "a", "c", "d", "closed"]
        );
    }

    /// The order kept comes first; a new pin and a lone window after, as they came.
    #[test]
    fn buttons_follow_the_order_kept() {
        let group = |key: GroupKey| Group {
            key,
            pin: None,
            windows: Vec::new(),
        };
        let groups = vec![
            group(GroupKey::Pin(PathBuf::from(r"C:\pins\Edge.lnk"))),
            group(GroupKey::Pin(PathBuf::from(r"C:\pins\New.lnk"))),
            group(GroupKey::App(AppId::Model("Notepad".into()))),
            group(GroupKey::Lone(WindowRef::from_raw(7))),
        ];
        let order: Vec<String> = ["app:notepad", "pin:edge.lnk"].map(String::from).to_vec();
        let keys: Vec<Option<String>> = ordered(groups, &order)
            .iter()
            .map(|g| order_key(&g.key))
            .collect();
        assert_eq!(
            keys,
            [
                Some("app:notepad".into()),
                Some("pin:edge.lnk".into()),
                Some("pin:new.lnk".into()),
                None
            ]
        );
    }

    fn pin(name: &str, target: &str, id: Option<&str>) -> Pin {
        Pin {
            link: PathBuf::from(format!(r"C:\pins\{name}.lnk")),
            name: name.into(),
            target: Some(PathBuf::from(target)),
            model_id: id.map(Into::into),
        }
    }

    fn window(raw: isize, program: &str, id: Option<&str>) -> TaskWindow {
        let program = PathBuf::from(program);
        TaskWindow {
            window: WindowRef::from_raw(raw),
            title: format!("window {raw}"),
            app: Some(id.map_or_else(
                || AppId::Program(program.clone()),
                |id| AppId::Model(id.into()),
            )),
            program: Some(program),
            minimized: false,
        }
    }

    #[test]
    fn pins_come_first_with_their_windows_then_apps_in_the_order_they_came() {
        let pins = [
            pin("Edge", r"C:\edge\msedge.exe", Some("MSEdge")),
            pin("Notepad", r"C:\Windows\notepad.exe", None),
        ];
        let windows = [
            window(1, r"C:\tools\calc.exe", None),
            window(2, r"c:\windows\NOTEPAD.EXE", None),
            window(3, r"C:\edge\msedge.exe", Some("MSEdge")),
            window(4, r"C:\tools\calc.exe", None),
            window(5, r"C:\word\winword.exe", Some("Word")),
        ];
        let got = groups(&pins, &windows, false);
        let shape: Vec<(Option<usize>, Vec<usize>)> =
            got.iter().map(|g| (g.pin, g.windows.clone())).collect();
        assert_eq!(
            shape,
            [
                (Some(0), vec![2]),
                (Some(1), vec![1]),
                (None, vec![0, 3]),
                (None, vec![4]),
            ]
        );
        assert_eq!(got[3].key, GroupKey::App(AppId::Model("Word".into())));
    }

    #[test]
    fn the_file_explorer_pin_takes_prostors_windows_when_prostor_opens_folders() {
        let pins = [pin(
            "File Explorer",
            r"C:\Windows\explorer.exe",
            Some("Microsoft.Windows.Explorer"),
        )];
        let windows = [window(
            1,
            r"C:\Prostor\prostor.exe",
            Some(arke_core::product::APP_ID),
        )];
        assert_eq!(groups(&pins, &windows, true)[0].windows, vec![0]);
        let apart = groups(&pins, &windows, false);
        assert_eq!((apart.len(), apart[0].windows.len()), (2, 0));
        // An old pin with no id, by its program.
        let mut old = pins[0].clone();
        old.model_id = None;
        assert!(is_file_explorer(&old));
        assert!(!is_file_explorer(&pin(
            "Notes",
            r"C:\Windows\notepad.exe",
            None
        )));
    }

    #[test]
    fn a_pin_with_an_id_takes_only_windows_with_that_id() {
        let pins = [pin("Chrome", r"C:\chrome\chrome.exe", Some("Chrome"))];
        // A Chrome app window carries its own id: a button of its own, as in Windows.
        let windows = [
            window(1, r"C:\chrome\chrome.exe", Some("Chrome._crx_abc")),
            window(2, r"C:\chrome\chrome.exe", Some("chrome")),
            window(3, r"C:\chrome\chrome.exe", None),
        ];
        let got = groups(&pins, &windows, false);
        assert_eq!(got[0].windows, [1, 2]);
        assert_eq!(got[1].windows, [0]);
    }

    #[test]
    fn a_window_of_an_unknown_app_stands_alone() {
        let mut lone = window(7, r"C:\x.exe", None);
        lone.app = None;
        lone.program = None;
        let got = groups(&[], &[lone.clone(), lone], false);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].key, GroupKey::Lone(WindowRef::from_raw(7)));
    }
}
