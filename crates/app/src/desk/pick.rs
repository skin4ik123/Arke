//! Which desktop items are selected and where the keys go. The desktop's rules are spatial, as
//! the shell's are: an arrow goes to the nearest icon that way; Shift extends in the view's
//! order; typing goes to the next item whose name starts so.

use std::collections::HashSet;

/// An item's place for the arrow keys: its icon's center, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Spot {
    pub(super) x: f32,
    pub(super) y: f32,
}

/// An arrow key's direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    Left,
    Right,
    Up,
    Down,
}

impl Way {
    /// The direction an arrow key names (`left`, `right`, `up`, `down`).
    pub(super) fn of_key(key: &str) -> Option<Self> {
        match key {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

/// The selection, by the items' parsing names, so it outlives the layout being read again.
#[derive(Debug, Default)]
pub(super) struct Pick {
    selected: HashSet<String>,
    /// The item the keyboard is on.
    cursor: Option<String>,
    /// Where Shift+click and Shift+arrows extend from.
    anchor: Option<String>,
}

impl Pick {
    pub(super) fn is_selected(&self, name: &str) -> bool {
        self.selected.contains(name)
    }

    pub(super) fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    pub(super) fn len(&self) -> usize {
        self.selected.len()
    }

    /// The selected items, in `order` (the view's order).
    pub(super) fn in_order<'a>(&self, order: &[&'a str]) -> Vec<&'a str> {
        order
            .iter()
            .copied()
            .filter(|name| self.selected.contains(*name))
            .collect()
    }

    /// Selects only `name`, which the keyboard goes to and extending starts from.
    pub(super) fn select_only(&mut self, name: &str) {
        self.selected.clear();
        self.selected.insert(name.to_owned());
        self.cursor = Some(name.to_owned());
        self.anchor = Some(name.to_owned());
    }

    /// Ctrl+click: `name` in or out of the selection; the keyboard and extending go there.
    pub(super) fn toggle(&mut self, name: &str) {
        if !self.selected.remove(name) {
            self.selected.insert(name.to_owned());
        }
        self.cursor = Some(name.to_owned());
        self.anchor = Some(name.to_owned());
    }

    /// Shift+click or Shift+arrow: the items from the anchor to `name` in `order`; with `add`
    /// (Ctrl held too) on top of what is selected. Without an anchor, `name` alone.
    pub(super) fn extend(&mut self, order: &[&str], name: &str, add: bool) {
        let from = self
            .anchor
            .as_deref()
            .and_then(|a| order.iter().position(|n| *n == a));
        let to = order.iter().position(|n| *n == name);
        let (Some(from), Some(to)) = (from, to) else {
            self.select_only(name);
            return;
        };
        if !add {
            self.selected.clear();
        }
        let (low, high) = (from.min(to), from.max(to));
        self.selected
            .extend(order[low..=high].iter().map(|n| (*n).to_owned()));
        self.cursor = Some(name.to_owned());
    }

    /// Ctrl+arrow: the keyboard goes to `name`, the selection stays.
    pub(super) fn move_cursor(&mut self, name: &str) {
        self.cursor = Some(name.to_owned());
    }

    pub(super) fn clear(&mut self) {
        self.selected.clear();
    }

    /// Ctrl+A.
    pub(super) fn select_all(&mut self, order: &[&str]) {
        self.selected = order.iter().map(|n| (*n).to_owned()).collect();
    }

    /// The marquee's choice: `inside` on top of `base`, or, with `toggle` (Ctrl held), `base`
    /// with `inside` flipped, as the shell's marquee does.
    pub(super) fn set_marquee(&mut self, base: &HashSet<String>, inside: &[&str], toggle: bool) {
        let mut selected = base.clone();
        for name in inside {
            if toggle && base.contains(*name) {
                selected.remove(*name);
            } else {
                selected.insert((*name).to_owned());
            }
        }
        self.selected = selected;
    }

    /// What is selected now, for a marquee to start from.
    pub(super) fn snapshot(&self) -> HashSet<String> {
        self.selected.clone()
    }

    /// Forgets items no longer on the desktop.
    pub(super) fn keep_only(&mut self, names: &HashSet<&str>) {
        self.selected.retain(|n| names.contains(n.as_str()));
        if self.cursor.as_deref().is_some_and(|c| !names.contains(c)) {
            self.cursor = None;
        }
        if self.anchor.as_deref().is_some_and(|a| !names.contains(a)) {
            self.anchor = None;
        }
    }
}

/// The item an arrow key goes to from `from`: the nearest one that way, an item in line counting
/// nearer than one as far off to the side.
pub(super) fn nearest(spots: &[Spot], from: usize, way: Way) -> Option<usize> {
    let here = *spots.get(from)?;
    spots
        .iter()
        .enumerate()
        .filter(|(ix, _)| *ix != from)
        .filter_map(|(ix, s)| {
            let (along, across) = match way {
                Way::Right => (s.x - here.x, s.y - here.y),
                Way::Left => (here.x - s.x, s.y - here.y),
                Way::Down => (s.y - here.y, s.x - here.x),
                Way::Up => (here.y - s.y, s.x - here.x),
            };
            (along > 0.5).then_some((ix, along + across.abs() * 3.))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(ix, _)| ix)
}

/// Where typing `typed` goes in `names` (the view's order) from the item at `from`: the first
/// item from there on (wrapping) whose name starts with it, ignoring case. The same letter typed
/// again and again steps through the items starting with it, as in File Explorer.
pub(super) fn find_by_prefix(names: &[&str], from: Option<usize>, typed: &str) -> Option<usize> {
    let typed = typed.to_lowercase();
    let mut letters = typed.chars();
    let first = letters.next()?;
    let repeated = letters.clone().next().is_some() && letters.all(|c| c == first);
    let (prefix, start) = if repeated || typed.chars().count() == 1 {
        // One letter (or one letter repeated): the next item after the current one.
        (first.to_string(), from.map_or(0, |f| f + 1))
    } else {
        (typed, from.unwrap_or(0))
    };
    let count = names.len();
    (0..count)
        .map(|step| (start + step) % count.max(1))
        .find(|&ix| names[ix].to_lowercase().starts_with(&prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Vec<Spot> {
        // Two columns of three, as the shell fills the desktop: down first.
        let mut spots = Vec::new();
        for col in 0..2 {
            for row in 0..3 {
                spots.push(Spot {
                    x: 40. + 78. * col as f32,
                    y: 40. + 98. * row as f32,
                });
            }
        }
        spots
    }

    #[test]
    fn arrows_go_to_the_nearest_icon_that_way() {
        let spots = grid();
        assert_eq!(nearest(&spots, 0, Way::Down), Some(1));
        assert_eq!(nearest(&spots, 1, Way::Right), Some(4));
        assert_eq!(nearest(&spots, 4, Way::Left), Some(1));
        assert_eq!(nearest(&spots, 2, Way::Up), Some(1));
        assert_eq!(nearest(&spots, 0, Way::Up), None);
        assert_eq!(nearest(&spots, 3, Way::Right), None);
    }

    #[test]
    fn shift_extends_from_the_anchor_in_view_order() {
        let order = ["a", "b", "c", "d"];
        let mut pick = Pick::default();
        pick.select_only("b");
        pick.extend(&order, "d", false);
        assert_eq!(pick.in_order(&order), ["b", "c", "d"]);
        pick.extend(&order, "a", false);
        assert_eq!(pick.in_order(&order), ["a", "b"]);
        assert_eq!(pick.cursor(), Some("a"));
    }

    #[test]
    fn ctrl_marquee_flips_what_it_covers() {
        let mut pick = Pick::default();
        let base: HashSet<String> = ["a".to_owned(), "b".to_owned()].into();
        pick.set_marquee(&base, &["b", "c"], true);
        assert!(pick.is_selected("a") && !pick.is_selected("b") && pick.is_selected("c"));
        pick.set_marquee(&base, &["b", "c"], false);
        assert_eq!(pick.len(), 3);
    }

    #[test]
    fn typing_goes_to_the_next_name_starting_so() {
        let names = ["Recycle Bin", "Report.txt", "Firefox", "readme.md"];
        assert_eq!(find_by_prefix(&names, None, "re"), Some(0));
        assert_eq!(find_by_prefix(&names, Some(0), "rep"), Some(1));
        assert_eq!(find_by_prefix(&names, Some(1), "r"), Some(3));
        assert_eq!(find_by_prefix(&names, Some(3), "rr"), Some(0));
        assert_eq!(find_by_prefix(&names, None, "x"), None);
    }

    #[test]
    fn items_gone_from_the_desktop_are_forgotten() {
        let mut pick = Pick::default();
        pick.select_only("a");
        pick.toggle("b");
        let names: HashSet<&str> = ["b"].into();
        pick.keep_only(&names);
        assert!(!pick.is_selected("a") && pick.is_selected("b"));
        assert_eq!(pick.cursor(), Some("b"));
    }
}
