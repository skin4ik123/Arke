//! Text typed with the wrong keyboard layout on: "ghjdjlybr" for «проводник», «цщкв» for
//! "word". Searches try the text as the other layout would have typed it when it finds nothing,
//! so a name is found however the keyboard was set. Russian ЙЦУКЕН and English QWERTY, the
//! pair on the computers this is for.

/// The keys of the English layout and the Russian layout's letters on the same keys, row by row
/// (the shifted signs Russian puts on digit keys are left alone: they are rarely in names).
const PAIRS: [(char, char); 33] = [
    ('q', 'й'),
    ('w', 'ц'),
    ('e', 'у'),
    ('r', 'к'),
    ('t', 'е'),
    ('y', 'н'),
    ('u', 'г'),
    ('i', 'ш'),
    ('o', 'щ'),
    ('p', 'з'),
    ('[', 'х'),
    (']', 'ъ'),
    ('a', 'ф'),
    ('s', 'ы'),
    ('d', 'в'),
    ('f', 'а'),
    ('g', 'п'),
    ('h', 'р'),
    ('j', 'о'),
    ('k', 'л'),
    ('l', 'д'),
    (';', 'ж'),
    ('\'', 'э'),
    ('z', 'я'),
    ('x', 'ч'),
    ('c', 'с'),
    ('v', 'м'),
    ('b', 'и'),
    ('n', 'т'),
    ('m', 'ь'),
    (',', 'б'),
    ('.', 'ю'),
    ('`', 'ё'),
];

/// `text` as it would read typed on the other layout: English keys become the Russian letters on
/// them, Russian letters the English keys. `None` when nothing changes (digits, spaces) or the
/// text mixes both alphabets (then it was typed on purpose).
#[must_use]
pub fn other_layout(text: &str) -> Option<String> {
    let latin = text.chars().any(|c| c.is_ascii_alphabetic());
    let cyrillic = text.chars().any(is_cyrillic);
    if latin == cyrillic {
        return None;
    }
    let swapped: String = text
        .chars()
        .map(|c| {
            let lower = c.to_lowercase().next().unwrap_or(c);
            let upper = c != lower;
            let mapped = PAIRS
                .iter()
                .find_map(|&(en, ru)| {
                    if latin && en == lower {
                        Some(ru)
                    } else if cyrillic && ru == lower {
                        Some(en)
                    } else {
                        None
                    }
                })
                .unwrap_or(c);
            if upper {
                mapped.to_uppercase().next().unwrap_or(mapped)
            } else {
                mapped
            }
        })
        .collect();
    (swapped != text).then_some(swapped)
}

const fn is_cyrillic(c: char) -> bool {
    matches!(c, '\u{0400}'..='\u{04FF}')
}

#[cfg(test)]
mod tests {
    use super::other_layout;

    #[test]
    fn english_keys_read_as_russian_and_back() {
        assert_eq!(other_layout("ghjdjlybr").as_deref(), Some("проводник"));
        assert_eq!(other_layout("цщкв").as_deref(), Some("word"));
        assert_eq!(other_layout("Pfzdrf").as_deref(), Some("Заявка"));
        assert_eq!(other_layout("ntktuhfvvf").as_deref(), Some("телеграмма"));
        // The keys of б, ю, ж, э, х, ъ and ё are punctuation in English.
        assert_eq!(other_layout(",kfyr").as_deref(), Some("бланк"));
    }

    #[test]
    fn mixed_or_letterless_text_is_left_alone() {
        assert_eq!(other_layout("Отчёт 2026 report"), None);
        assert_eq!(other_layout("2026"), None);
        assert_eq!(other_layout(""), None);
    }
}
