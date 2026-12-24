//! Which characters are letters, digits, upper case and so on, exactly as in Go. Rust's own answers
//! differ: ⓐ and combining vowels are alphabetic, and Ⅳ is upper case.
//!
//! `unicode.bin` holds Go's tables; test/parity/unicode_test.go writes it and says how.

use std::sync::LazyLock;

/// A set of characters as ranges, both ends included, in order.
#[derive(Debug, PartialEq)]
pub struct Table(Vec<(u32, u32)>);

impl Table {
    pub fn has(&self, c: char) -> bool {
        let c = c as u32;
        let i = self.0.partition_point(|r| r.1 < c);
        self.0.get(i).is_some_and(|r| r.0 <= c)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn number(&mut self) -> Option<u32> {
        let (mut n, mut shift) = (0, 0);
        loop {
            let (byte, rest) = self.0.split_first()?;
            self.0 = rest;
            n |= u32::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(n);
            }
            shift += 7;
        }
    }

    fn text(&mut self) -> Option<&'a [u8]> {
        let len = self.number()? as usize;
        let (text, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(text)
    }
}

/// The class a regular expression names in \p{}: a category (Lu, Letter) or a script (Greek), in any
/// case, with or without _, - and blanks. The bool says whether it is the class or all but it.
pub fn class(name: &str) -> Option<(Table, bool)> {
    let name: String = name.chars().filter(|c| !"_- ".contains(*c)).collect();
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "any" => return Some((Table(vec![(0, 0x10_FFFF)]), true)),
        "ascii" => return Some((Table(vec![(0, 0x7F)]), true)),
        "assigned" => return Some((class("cn")?.0, false)),
        _ => {}
    }
    let mut data = Reader(include_bytes!("unicode.bin"));
    loop {
        let names = data.text()?;
        let found = names
            .split(|b| *b == b'|')
            .any(|n| n.eq_ignore_ascii_case(name.as_bytes()));
        let count = data.number()?;
        let mut ranges = vec![];
        let mut at = 0;
        for _ in 0..count {
            let low = at + data.number()?;
            at = low + data.number()?;
            if found {
                ranges.push((low, at));
            }
        }
        if found {
            return Some((Table(ranges), true));
        }
    }
}

fn known(name: &str) -> Table {
    class(name).map_or(Table(vec![]), |c| c.0)
}

macro_rules! classes {
    ($($(#[$doc:meta])* $f:ident = $name:literal;)*) => {$(
        $(#[$doc])*
        pub fn $f(c: char) -> bool {
            static TABLE: LazyLock<Table> = LazyLock::new(|| known($name));
            TABLE.has(c)
        }
    )*};
}

classes! {
    /// Go's unicode.IsLetter.
    letter = "L";
    /// Go's unicode.IsDigit.
    digit = "Nd";
    /// Go's unicode.IsNumber.
    number = "N";
    /// Go's unicode.IsUpper.
    upper = "Lu";
    /// Go's unicode.IsLower.
    lower = "Ll";
    /// Go's unicode.Is(unicode.Pd, c).
    dash = "Pd";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_character_it_has_the_classes_go_gives_it() {
        for (c, want) in [
            ('a', [true, false, false, true]),
            ('É', [true, false, true, false]),
            ('5', [false, true, false, false]),
            ('٣', [false, true, false, false]),
            ('Ⅳ', [false; 4]),
            ('ⓐ', [false; 4]),
            ('ª', [true, false, false, false]),
            ('的', [true, false, false, false]),
            ('\u{93E}', [false; 4]),
        ] {
            assert_eq!([letter(c), digit(c), upper(c), lower(c)], want, "{c:?}");
        }
        assert!(dash('—') && dash('-') && !dash('−'));
    }

    #[test]
    fn given_any_spelling_of_a_class_it_finds_it() {
        let same = |a, b| assert!(class(a).unwrap() == class(b).unwrap(), "{a} {b}");
        same("Lu", "uppercase letter");
        same("Old_Italic", "olditalic");
        same("lc", "Cased_Letter");
        assert!(class("Nope").is_none() && class("").is_none());
        let (assigned, yes) = class("Assigned").unwrap();
        assert!(assigned.has('\u{378}') && !yes);
    }
}
