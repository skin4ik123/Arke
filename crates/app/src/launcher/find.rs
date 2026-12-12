//! What the launcher's search does with the text: the names that match it, the ones used most
//! first among equals, and the arithmetic it may be (`12*3,5`). Pure.

use arke_core::filter::{NameMatch, rank_names};

/// How much a launch counts against how well a name matches: a name used every day outranks a
/// slightly better match used never.
const USE_WEIGHT: f64 = 12.;

/// Uses that count at most (a program started hundreds of times doesn't bury every other).
const USE_CAP: f64 = 15.;

/// The best `limit` of `names` for `query`: how well each matches, raised by how much it was
/// used (`used[i]`, a frecency weight); the text as typed on the other keyboard layout when it
/// finds nothing as typed.
pub(crate) fn best(names: &[String], used: &[f64], query: &str, limit: usize) -> Vec<NameMatch> {
    let mut found = rank_names(names, query);
    // The whole name typed is the one meant, however much another one was used.
    let typed = query.trim().to_lowercase();
    let whole = |m: &NameMatch| {
        names
            .get(m.index)
            .is_some_and(|n| n.to_lowercase() == typed)
    };
    let rank = |m: &NameMatch| {
        f64::from(m.score) + used.get(m.index).copied().unwrap_or(0.).min(USE_CAP) * USE_WEIGHT
    };
    found.sort_by(|a, b| {
        whole(b)
            .cmp(&whole(a))
            .then(rank(b).total_cmp(&rank(a)))
            .then(a.index.cmp(&b.index))
    });
    found.truncate(limit);
    found
}

/// The longest text [`calculate`] works out.
const MAX_SUM_LEN: usize = 256;

/// What `text` works out to when it is arithmetic: numbers (`,` or `.` for the decimal point),
/// `+ - * / ^`, `×` and `÷`, brackets. `None` for anything else, a lone number included (that is
/// a search).
pub(crate) fn calculate(text: &str) -> Option<f64> {
    // Sums people type are short; a long text isn't one. The parser goes a few calls deeper for
    // each bracket or sign, so this also keeps it far from the end of the stack.
    if text.len() > MAX_SUM_LEN {
        return None;
    }
    let tokens = tokens(text)?;
    if !tokens.iter().any(|t| matches!(t, Token::Op(_))) {
        return None;
    }
    let mut parser = Parser { tokens, at: 0 };
    let value = parser.sum()?;
    (parser.at == parser.tokens.len() && value.is_finite()).then_some(value)
}

/// `value` for showing: at most ten decimals, no trailing zeros, with `decimal` for the point.
pub(crate) fn format_number(value: f64, decimal: char) -> String {
    let text = format!("{value:.10}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    let text = if text == "-0" { "0" } else { text };
    text.replace('.', &decimal.to_string())
}

/// The decimal point the user typed (`,` when the text has one between digits), else `.`.
pub(crate) fn decimal_of(text: &str) -> char {
    let chars: Vec<char> = text.chars().collect();
    let comma = chars
        .windows(3)
        .any(|w| w[0].is_ascii_digit() && w[1] == ',' && w[2].is_ascii_digit());
    if comma { ',' } else { '.' }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Number(f64),
    Op(char),
    Open,
    Close,
}

fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            ' ' | '\u{a0}' => {
                chars.next();
            }
            '0'..='9' | '.' | ',' => {
                let mut number = String::new();
                while let Some(&d) = chars.peek() {
                    match d {
                        '0'..='9' => number.push(d),
                        '.' | ',' => number.push('.'),
                        _ => break,
                    }
                    chars.next();
                }
                out.push(Token::Number(number.parse().ok()?));
            }
            '+' | '-' | '*' | '/' | '^' => {
                out.push(Token::Op(c));
                chars.next();
            }
            '×' | 'x' | 'х' => {
                out.push(Token::Op('*'));
                chars.next();
            }
            '÷' => {
                out.push(Token::Op('/'));
                chars.next();
            }
            '(' => {
                out.push(Token::Open);
                chars.next();
            }
            ')' => {
                out.push(Token::Close);
                chars.next();
            }
            _ => return None,
        }
    }
    Some(out)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.at).copied()
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        while let Some(Token::Op(op @ ('+' | '-'))) = self.peek() {
            self.at += 1;
            let right = self.product()?;
            value = if op == '+' {
                value + right
            } else {
                value - right
            };
        }
        Some(value)
    }

    fn product(&mut self) -> Option<f64> {
        let mut value = self.power()?;
        while let Some(Token::Op(op @ ('*' | '/'))) = self.peek() {
            self.at += 1;
            let right = self.power()?;
            value = if op == '*' {
                value * right
            } else {
                value / right
            };
        }
        Some(value)
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.peek() == Some(Token::Op('^')) {
            self.at += 1;
            // Right to left: 2^3^2 is 2^9.
            let exponent = self.power()?;
            return Some(base.powf(exponent));
        }
        Some(base)
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            Token::Op('-') => {
                self.at += 1;
                Some(-self.unary()?)
            }
            Token::Op('+') => {
                self.at += 1;
                self.unary()
            }
            Token::Number(n) => {
                self.at += 1;
                Some(n)
            }
            Token::Open => {
                self.at += 1;
                let value = self.sum()?;
                (self.peek()? == Token::Close).then(|| {
                    self.at += 1;
                    value
                })
            }
            Token::Op(_) | Token::Close => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_works_out_and_searches_dont() {
        assert_eq!(calculate("2+2*2"), Some(6.));
        assert_eq!(calculate("(2+2)*2"), Some(8.));
        assert_eq!(calculate("12,5 * 4"), Some(50.));
        assert_eq!(calculate("2^3^2"), Some(512.));
        assert_eq!(calculate("-3 + 1"), Some(-2.));
        assert_eq!(calculate("10 / 4"), Some(2.5));
        assert_eq!(calculate("7х6"), Some(42.));
        assert_eq!(calculate("1/0"), None);
        assert_eq!(calculate("2024"), None);
        assert_eq!(calculate("word"), None);
        assert_eq!(calculate("(2+3"), None);
    }

    #[test]
    fn a_very_long_or_deep_text_is_no_sum() {
        let deep = format!("{}1{}", "(".repeat(5000), ")".repeat(5000));
        assert_eq!(calculate(&deep), None);
        assert_eq!(calculate(&"-".repeat(100_000)), None);
        let nested = format!("{}1+1{}", "(".repeat(100), ")".repeat(100));
        assert_eq!(calculate(&nested), Some(2.));
    }

    #[test]
    fn numbers_show_with_the_point_typed() {
        assert_eq!(format_number(2.5, ','), "2,5");
        assert_eq!(format_number(1. / 3., '.'), "0.3333333333");
        assert_eq!(format_number(42., ','), "42");
        assert_eq!(format_number(-0.0, '.'), "0");
        assert_eq!(decimal_of("12,5*4"), ',');
        assert_eq!(decimal_of("1, 2"), '.');
    }

    #[test]
    fn a_program_used_often_comes_before_an_equal_match() {
        let names: Vec<String> = ["Paint", "Paint 3D"].iter().map(|s| (*s).into()).collect();
        let found = best(&names, &[0., 10.], "pain", 5);
        assert_eq!(found[0].index, 1);
        // The whole name typed: that one.
        let found = best(&names, &[0., 10.], "paint", 5);
        assert_eq!(found[0].index, 0);
        let found = best(&names, &[0., 0.], "paint", 1);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].index, 0);
    }
}
