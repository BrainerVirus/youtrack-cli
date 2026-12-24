//! Text compared in any case, by Unicode's simple case folding: one character for one, as Go's
//! strings.EqualFold, strings.ToLower and (?i) do. Rust's own mappings differ: they turn ß into SS,
//! and Σ into ς or σ by its place in the word.

/// The characters that differ only in case, where that is more than one pair of an upper and a
/// lower case letter.
const GROUPS: [&str; 34] = [
    "Kk\u{212A}",
    "Ssſ",
    "µΜμ",
    "Åå\u{212B}",
    "ßẞ",
    "Ǆǅǆ",
    "Ǉǈǉ",
    "Ǌǋǌ",
    "Ǳǲǳ",
    "\u{345}Ιι\u{1FBE}",
    "\u{390}\u{1FD3}",
    "Ββϐ",
    "Εεϵ",
    "Θθϑϴ",
    "Κκϰ",
    "Ππϖ",
    "Ρρϱ",
    "Σςσ",
    "Φφϕ",
    "Ωω\u{2126}",
    "\u{3B0}\u{1FE3}",
    "Вв\u{1C80}",
    "Дд\u{1C81}",
    "Оо\u{1C82}",
    "Сс\u{1C83}",
    "Тт\u{1C84}\u{1C85}",
    "Ъъ\u{1C86}",
    "Ѣѣ\u{1C87}",
    "\u{1C88}Ꙋꙋ",
    "Ṡṡẛ",
    "ﬅﬆ",
    "ᾳᾼ",
    "ῃῌ",
    "ῳῼ",
];

/// Every character that differs from `c` only in case, `c` with them; `c` fills the rest.
pub fn orbit(c: char) -> [char; 4] {
    let mut all = [c; 4];
    if c.is_ascii() && !matches!(c, 'k' | 'K' | 's' | 'S') {
        all[1] = c.to_ascii_lowercase();
        all[2] = c.to_ascii_uppercase();
        return all;
    }
    if let Some(group) = GROUPS.iter().find(|g| g.contains(c)) {
        for (to, from) in all.iter_mut().zip(group.chars()) {
            *to = from;
        }
        return all;
    }
    match c {
        // Its upper case is I, whose lower case is i.
        'ı' => {}
        // Rust maps these to two characters.
        '\u{1F80}'..='\u{1FAF}' => all[1] = char::from_u32(c as u32 ^ 8).unwrap_or(c),
        _ => {
            all[1] = single(c.to_lowercase()).unwrap_or(c);
            all[2] = single(c.to_uppercase()).unwrap_or(c);
        }
    }
    all
}

fn single(mut all: impl Iterator<Item = char>) -> Option<char> {
    all.next().filter(|_| all.next().is_none())
}

/// The one character that stands for all those of its orbit.
fn key(c: char) -> char {
    orbit(c).into_iter().min().unwrap_or(c)
}

/// Go's strings.EqualFold.
pub fn same_text(a: &str, b: &str) -> bool {
    a.chars().map(key).eq(b.chars().map(key))
}

/// Go's strings.ToLower.
pub fn lower(s: &str) -> String {
    let one = |c: char| c.to_lowercase().next().unwrap_or(c);
    s.chars().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters new in Unicode 18, which Rust 1.100 has and Go 1.27 does not, and their partners.
    fn newer(c: char) -> bool {
        matches!(
            c,
            '\u{277}' | '\u{27C}' | '\u{A7DD}' | '\u{A7E2}' | '\u{AB4B}' | '\u{AB4C}'
        ) || matches!(c, '\u{AB6C}' | '\u{AB6D}' | '\u{1DF40}'..='\u{1DFFF}')
    }

    /// The same sum in Go: for each rune but the surrogates, in order, its unicode.SimpleFold orbit
    /// sorted, each rune r as h = (h ^ r) * 1099511628211 (FNV-1a).
    #[test]
    fn given_any_character_it_folds_as_go() {
        let mut sum = 14_695_981_039_346_656_037_u64;
        for c in '\0'..=char::MAX {
            let mut all = if newer(c) { vec![c] } else { orbit(c).to_vec() };
            all.push(c);
            all.sort_unstable();
            all.dedup();
            for x in all {
                sum = (sum ^ u64::from(x as u32)).wrapping_mul(1_099_511_628_211);
            }
        }
        assert_eq!(sum, 0x80d7_2d87_659e_b6a2);
    }

    #[test]
    fn given_names_in_another_case_it_matches_them_as_go() {
        for (a, b, same) in [
            ("ΟΔΟΣ", "οδος", true),
            ("ΟΔΟΣ", "οδοσ", true),
            ("ǅemal", "ǄEMAL", true),
            ("Kim", "\u{212A}im", true),
            ("Weiß", "WEISS", false),
            ("İlkay", "ilkay", false),
            ("ab", "abc", false),
        ] {
            assert_eq!(same_text(a, b), same, "{a} {b}");
        }
        assert_eq!(lower("ΟΔΟΣ İI"), "οδοσ ii");
    }
}
