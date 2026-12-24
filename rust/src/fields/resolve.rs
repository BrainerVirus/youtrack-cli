//! Which field, value or user a typed text means. It is matched in steps, and the first step with
//! any match decides:
//!
//! 1. exactly;
//! 2. ignoring case;
//! 3. for field names, ignoring separators and a plural ending; for values, ignoring dash variants,
//!    repeated spaces and the spaces before a comma, then as a whole-word prefix (`word_prefix`);
//!    for users, an e-mail address, then a full name.
//!
//! One match in a step resolves the text, from step 3 on with a note, so that what is written in
//! place of the text typed is never hidden. Several matches are an error that lists them. Without
//! any, close names are only ever suggested, never written.

use crate::fault::quoted;

use super::define::{Definition, User};

const MAX_SUGGESTED: usize = 3;

/// Unicode's simple lower case, as Go's strings.ToLower: one character for one.
pub fn lower(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'İ' => 'i',
            c => c.to_lowercase().next().unwrap_or(c),
        })
        .collect()
}

/// The character all those that differ only in case share; ß and ı have no such partner.
fn folded(c: char) -> char {
    let only = |mut all: std::char::ToUppercase| all.next().filter(|_| all.next().is_none());
    let same = |c: char| {
        let mut all = c.to_lowercase();
        all.next().filter(|_| all.next().is_none()).unwrap_or(c)
    };
    match c {
        c if c.is_ascii() => c.to_ascii_lowercase(),
        'ı' => c,
        c => same(only(c.to_uppercase()).unwrap_or(c)),
    }
}

/// Go's strings.EqualFold.
pub fn same_text(a: &str, b: &str) -> bool {
    a.chars().map(folded).eq(b.chars().map(folded))
}

/// Why a typed field name was refused.
pub struct Unknown {
    pub msg: String,
    /// The closest field names, best first.
    pub suggest: Vec<String>,
}

/// `did you mean "a", "b" or "c"?`, each name once.
pub fn did_you_mean(names: &[String]) -> String {
    let mut shown: Vec<String> = vec![];
    for q in names.iter().map(|n| quoted(n)) {
        if !shown.contains(&q) {
            shown.push(q);
        }
    }
    let last = shown.pop().unwrap_or_default();
    if shown.is_empty() {
        format!("did you mean {last}?")
    } else {
        format!("did you mean {} or {last}?", shown.join(", "))
    }
}

/// The index of the definition a typed name means, and a note when it is not the name as typed
/// apart from case.
pub fn resolve_field(
    defs: &[Definition],
    name: &str,
    project: &str,
) -> std::result::Result<(usize, String), Unknown> {
    if let Some(done) = by_localized_name(defs, name, project) {
        return done;
    }
    let steps: [fn(&str, &str) -> bool; 3] = [|a, b| a == b, same_text, same_field_name];
    let shown = quoted(name);
    for (i, step) in steps.iter().enumerate() {
        let mut found = (0..defs.len()).filter(|d| step(&defs[*d].name, name));
        let Some(first) = found.next() else { continue };
        let mut suggest: Vec<String> = found.map(|d| defs[d].name.clone()).collect();
        let used = &defs[first].name;
        if suggest.is_empty() {
            let note = if i < 2 {
                String::new()
            } else {
                format!("using field {} for {shown}", quoted(used))
            };
            return Ok((first, note));
        }
        suggest.insert(0, used.clone());
        return Err(Unknown {
            msg: format!(
                "project {project} has no custom field {shown}, and it could mean more than one; {} (`ytrack project fields {project}` shows their types and values)",
                did_you_mean(&suggest)
            ),
            suggest,
        });
    }
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    let suggest = close_names(&names, name, field_key);
    let close = if suggest.is_empty() {
        String::new()
    } else {
        format!("; {}", did_you_mean(&suggest))
    };
    Err(Unknown {
        msg: format!(
            "project {project} has no custom field {shown}{close} (`ytrack project fields {project}` shows their types and values); its fields:\n  {}",
            names.join("\n  ")
        ),
        suggest,
    })
}

/// Matches the names and the localized names exactly, then ignoring case. None when no localized
/// name decides, so the other rules apply.
fn by_localized_name(
    defs: &[Definition],
    name: &str,
    project: &str,
) -> Option<std::result::Result<(usize, String), Unknown>> {
    let steps: [fn(&str, &str) -> bool; 2] = [|a, b| a == b, same_text];
    for same in steps {
        let (mut found, mut how, mut alias) = (vec![], vec![], false);
        for (i, d) in defs.iter().enumerate() {
            if same(&d.name, name) {
                how.push(quoted(&d.name));
            } else if !d.localized_name.is_empty() && same(&d.localized_name, name) {
                how.push(format!(
                    "{} (shown as {})",
                    quoted(&d.name),
                    quoted(&d.localized_name)
                ));
                alias = true;
            } else {
                continue;
            }
            found.push(i);
        }
        let shown = quoted(name);
        match found[..] {
            [] => continue,
            _ if !alias => return None,
            [only] => {
                let used = quoted(&defs[only].name);
                let note =
                    format!("using field {used} for {shown} (its name in the instance's language)");
                return Some(Ok((only, note)));
            }
            _ => {
                return Some(Err(Unknown {
                    msg: format!(
                        "{shown} names more than one field: {}; ytrack does not guess, so give the field's name (`ytrack project fields {project}` shows them)",
                        how.join(" and ")
                    ),
                    suggest: found.iter().map(|i| defs[*i].name.clone()).collect(),
                }));
            }
        }
    }
    None
}

/// Unicode's dash punctuation, and the minus sign.
fn is_dash(c: char) -> bool {
    c == '-'
        || matches!(
            c as u32,
            0x58A | 0x5BE | 0x1400 | 0x1806 | 0x2010
                ..=0x2015
                    | 0x2212
                    | 0x2E17
                    | 0x2E1A
                    | 0x2E3A
                    | 0x2E3B
                    | 0x2E40
                    | 0x2E5D
                    | 0x301C
                    | 0x3030
                    | 0x30A0
                    | 0xFE31
                    | 0xFE32
                    | 0xFE58
                    | 0xFE63
                    | 0xFF0D
                    | 0x10D6E
                    | 0x10EAD
        )
}

/// A field name without case or separators.
pub fn field_key(s: &str) -> String {
    let kept = |c: &char| !c.is_whitespace() && !matches!(c, '_' | '.') && !is_dash(*c);
    lower(s).chars().filter(kept).collect()
}

/// Whether two field names differ only in case, separators and a plural ending.
fn same_field_name(a: &str, b: &str) -> bool {
    let (a, b) = (field_key(a), field_key(b));
    let plural = |p: &str, s: &str| {
        let more = p.strip_prefix(s);
        more == Some("s")
            || more == Some("es")
            || s.strip_suffix('y')
                .is_some_and(|stem| p.strip_prefix(stem) == Some("ies"))
    };
    !a.is_empty() && (a == b || plural(&a, &b) || plural(&b, &a))
}

/// A value in lower case, every dash a hyphen, runs of spaces one space and no space before a
/// comma. Whether a space follows a comma stays, since in a list an unspaced one separates values.
pub fn value_key(s: &str) -> String {
    let plain: String = lower(s)
        .chars()
        .map(|c| if is_dash(c) { '-' } else { c })
        .collect();
    let words: Vec<&str> = plain.split_whitespace().collect();
    words.join(" ").replace(" ,", ",")
}

/// `value_key` for full names and e-mail addresses, with one space after every comma: a list of
/// logins never has one inside a login.
pub fn user_key(s: &str) -> String {
    value_key(&s.replace(',', ", "))
}

/// Whether a value typed reads as a version number, such as 2.1 or v1.
fn version_like(s: &str) -> bool {
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    s.strip_prefix('v').unwrap_or(s).split('.').all(number)
}

/// Whether `s` goes on after `p` with a space, a spaced dash or a comma and a space, then a letter
/// or a digit; both are value keys. After a version number only the comma counts: "2.1 – 2.2" and
/// "v2 beta" are other versions, "3.0, 2026" is a longer name of the same one.
fn word_prefix(s: &str, p: &str) -> bool {
    let Some(rest) = s.strip_prefix(p).filter(|r| !p.is_empty() && !r.is_empty()) else {
        return false;
    };
    let after = match rest.strip_prefix(", ") {
        Some(after) => Some(after),
        None if version_like(p) => None,
        None => rest.strip_prefix(" - ").or(rest.strip_prefix(' ')),
    };
    // Fractions, Roman and circled numerals are neither letters nor digits.
    let numeral = |c: char| {
        matches!(c as u32, 0xB2 | 0xB3 | 0xB9 | 0xBC..=0xBE | 0x9F4..=0x9F9 | 0x2070 | 0x2074..=0x2079
            | 0x2080..=0x2089 | 0x2150..=0x2182 | 0x2185..=0x218B | 0x2460..=0x24FF | 0x2776..=0x2793
            | 0x3007 | 0x3021..=0x3029 | 0x3038..=0x303A | 0x3192..=0x3195 | 0x3220..=0x3229
            | 0x3248..=0x325F | 0x3280..=0x3289 | 0x32B1..=0x32BF)
    };
    after
        .and_then(|a| a.chars().next())
        .is_some_and(|c| c.is_alphanumeric() && !numeral(c))
}

/// What a typed value or user matched.
pub enum Pick {
    /// The name to write, and whether that needs a note.
    One(String, bool),
    Many(Vec<String>),
    /// Nothing; these are close.
    None(Vec<String>),
}

pub fn pick_value(names: &[&str], typed: &str) -> Pick {
    let key = value_key(typed);
    let steps: [&dyn Fn(&str) -> bool; 4] = [
        &|n| n == typed,
        &|n| same_text(n, typed),
        &|n| value_key(n) == key,
        &|n| word_prefix(&value_key(n), &key),
    ];
    for (i, step) in steps.iter().enumerate() {
        let found: Vec<String> = names
            .iter()
            .filter(|n| step(n))
            .map(|n| n.to_string())
            .collect();
        match &found[..] {
            [] => {}
            [one] => return Pick::One(one.clone(), i >= 2),
            _ => return Pick::Many(found),
        }
    }
    Pick::None(close_names(names, typed, value_key))
}

pub fn pick_user(users: &[User], typed: &str) -> Pick {
    let key = user_key(typed);
    let steps: [&dyn Fn(&User) -> bool; 4] = [
        &|u| u.login == typed,
        &|u| same_text(&u.login, typed),
        &|u| !u.email.is_empty() && same_text(&u.email, typed),
        &|u| !u.full_name.is_empty() && user_key(&u.full_name) == key,
    ];
    for (i, step) in steps.iter().enumerate() {
        let found: Vec<String> = users
            .iter()
            .filter(|u| step(u))
            .map(|u| u.login.clone())
            .collect();
        match &found[..] {
            [] => {}
            [one] => return Pick::One(one.clone(), i >= 2),
            _ => return Pick::Many(found),
        }
    }
    let close = |u: &&User| {
        !key.is_empty() && (lower(&u.login).contains(&key) || user_key(&u.full_name).contains(&key))
    };
    let close = users.iter().filter(close).take(MAX_SUGGESTED);
    Pick::None(close.map(|u| u.login.clone()).collect())
}

/// The names close to what was typed: a prefix or a substring of the key, else at most two edits
/// away, best first.
fn close_names(names: &[&str], typed: &str, key: fn(&str) -> String) -> Vec<String> {
    let t = key(typed);
    if t.is_empty() {
        return vec![];
    }
    let mut close: Vec<(usize, &str)> = vec![];
    for name in names {
        let k = key(name);
        if k.starts_with(&t) {
            close.push((0, name));
        } else if t.len() >= 3 && k.contains(&t) {
            close.push((1, name));
        } else {
            let d = edit_distance(&k, &t);
            if d <= 2 && d < t.len() {
                close.push((1 + d, name));
            }
        }
    }
    close.sort_by_key(|(rank, _)| *rank);
    let best = close.iter().take(MAX_SUGGESTED);
    best.map(|(_, name)| name.to_string()).collect()
}

/// The Levenshtein distance in characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let best = (row[j + 1] + 1)
                .min(row[j] + 1)
                .min(diagonal + usize::from(x != *y));
            diagonal = std::mem::replace(&mut row[j + 1], best);
        }
    }
    row[b.len()]
}
