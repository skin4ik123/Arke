//! A file's own details its owner can edit, as File Explorer's Details pane has them: title,
//! authors, tags, comments and the rating. Windows keeps them in the file (a document's
//! properties, a photo's or a song's tags) through the property handler of its type; which of them
//! that handler can write is told too ([`DocProps::writable`]).

use serde::{Deserialize, Serialize};

/// One of the details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DocField {
    /// The title (a document's, a song's).
    Title,
    /// Who made it, several.
    Authors,
    /// Words to find it by, several.
    Tags,
    /// A note about it.
    Comments,
    /// One to five stars.
    Rating,
}

impl DocField {
    /// In the order the Details pane lists them.
    pub const ALL: [Self; 5] = [
        Self::Title,
        Self::Authors,
        Self::Tags,
        Self::Comments,
        Self::Rating,
    ];

    const fn bit(self) -> u8 {
        match self {
            Self::Title => 1,
            Self::Authors => 2,
            Self::Tags => 4,
            Self::Comments => 8,
            Self::Rating => 16,
        }
    }

    /// Whether the field holds a list (authors, tags), written as text with `;` between.
    pub const fn is_list(self) -> bool {
        matches!(self, Self::Authors | Self::Tags)
    }
}

/// A file's editable details as read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocProps {
    /// The title.
    pub title: Option<String>,
    /// The authors.
    pub authors: Vec<String>,
    /// The tags.
    pub tags: Vec<String>,
    /// The comments.
    pub comments: Option<String>,
    /// Stars, 1 to 5 ([`stars_of_rating`]); `None` when not rated.
    pub rating: Option<u8>,
    /// Which fields the file's property handler can write, as [`DocField`] bits.
    writable: u8,
}

impl DocProps {
    /// Marks `field` as one the file can take.
    pub const fn allow(&mut self, field: DocField) {
        self.writable |= field.bit();
    }

    /// Whether `field` can be written to this file.
    pub const fn writable(&self, field: DocField) -> bool {
        self.writable & field.bit() != 0
    }

    /// Whether there is nothing to show: no value and nothing writable.
    pub fn is_empty(&self) -> bool {
        self.writable == 0
            && self.title.is_none()
            && self.authors.is_empty()
            && self.tags.is_empty()
            && self.comments.is_none()
            && self.rating.is_none()
    }

    /// `field` as text to show and edit: a list joined with `; `, the stars as a number.
    pub fn text(&self, field: DocField) -> String {
        match field {
            DocField::Title => self.title.clone().unwrap_or_default(),
            DocField::Authors => join_list(&self.authors),
            DocField::Tags => join_list(&self.tags),
            DocField::Comments => self.comments.clone().unwrap_or_default(),
            DocField::Rating => self.rating.map_or_else(String::new, |s| s.to_string()),
        }
    }
}

/// A change of one field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocEdit {
    /// The field changed.
    pub field: DocField,
    /// The text typed (a list with `;` between); for the rating the stars, `0` to clear it.
    pub value: String,
}

/// A list as typed: split at `;`, trimmed, empty parts dropped.
pub fn split_list(text: &str) -> Vec<String> {
    text.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A list as shown: `a; b`.
pub fn join_list(list: &[String]) -> String {
    list.join("; ")
}

/// Windows' rating (1 to 99) as stars, as File Explorer shows it: 1, 25, 50, 75 and 99 are one to
/// five stars, values between go to the nearest. `None` for 0 (not rated).
pub const fn stars_of_rating(rating: u32) -> Option<u8> {
    match rating {
        0 => None,
        1..=12 => Some(1),
        13..=37 => Some(2),
        38..=62 => Some(3),
        63..=87 => Some(4),
        _ => Some(5),
    }
}

/// Stars as Windows' rating: what File Explorer writes for one to five stars; 0 clears it.
pub const fn rating_of_stars(stars: u8) -> u32 {
    match stars {
        0 => 0,
        1 => 1,
        2 => 25,
        3 => 50,
        4 => 75,
        _ => 99,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_split_and_join() {
        assert_eq!(split_list(" a ; b;;c "), ["a", "b", "c"]);
        assert!(split_list(" ; ").is_empty());
        assert_eq!(join_list(&["a".into(), "b".into()]), "a; b");
    }

    /// File Explorer's star values both ways, and what lies between.
    #[test]
    fn stars_and_ratings() {
        for stars in 1..=5 {
            assert_eq!(stars_of_rating(rating_of_stars(stars)), Some(stars));
        }
        assert_eq!(stars_of_rating(0), None);
        assert_eq!(stars_of_rating(60), Some(3));
        assert_eq!(rating_of_stars(0), 0);
    }

    /// What can be written is kept per field; nothing read and nothing writable is empty.
    #[test]
    fn writable_fields() {
        let mut props = DocProps::default();
        assert!(props.is_empty());
        props.allow(DocField::Tags);
        assert!(props.writable(DocField::Tags) && !props.writable(DocField::Title));
        assert!(!props.is_empty());
        props.tags = vec!["sea".into(), "ship".into()];
        assert_eq!(props.text(DocField::Tags), "sea; ship");
    }
}
