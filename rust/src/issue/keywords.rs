//! The English keywords YouTrack understands only on English instances, rewritten as the field they
//! stand for, which works on all of them.

struct Span {
    start: usize,
    len: usize,
    field: &'static str,
}

/// The keywords that `find` sees at the start of a word outside braces and double quotes: the field
/// to write and how many bytes it replaces. A keyword with nothing after it is left alone.
fn spans(s: &str, find: impl Fn(&str) -> Option<(&'static str, usize)>) -> Vec<Span> {
    let b = s.as_bytes();
    let blank = |c: u8| c == b' ' || (9..=13).contains(&c);
    let (mut found, mut depth, mut in_quotes, mut i) = (vec![], 0, false, 0);
    while i < b.len() {
        let c = b[i];
        match c {
            c if in_quotes => in_quotes = c != b'"',
            b'"' if depth == 0 => in_quotes = true,
            b'{' => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            _ => {}
        }
        let starts = !in_quotes
            && depth == 0
            && !matches!(c, b'"' | b'{' | b'(')
            && !blank(c)
            && (i == 0 || blank(b[i - 1]) || b[i - 1] == b'(');
        if starts {
            let more = |c: &u8| blank(*c) || matches!(c, b'(' | b')');
            let end = b[i..].iter().position(more).map_or(b.len(), |n| i + n);
            let last = s[end..].trim().is_empty();
            if let Some((field, len)) = find(&s[i..end]).filter(|(_, n)| *n < end - i || !last) {
                found.push(Span {
                    start: i,
                    len,
                    field,
                });
                i += len;
                continue;
            }
        }
        i += 1;
    }
    found
}

fn apply<'a>(s: &str, spans: impl IntoIterator<Item = &'a Span>) -> String {
    let (mut out, mut at) = (String::new(), 0);
    for span in spans {
        out += &s[at..span.start];
        out += span.field;
        at = span.start + span.len;
    }
    out + &s[at..]
}

/// A search with "for:" written as "Assignee:", and whether that changed it.
pub fn normalize_search(q: &str) -> (String, bool) {
    let found = spans(q, |word| {
        let head = word.as_bytes().get(..4)?;
        head.eq_ignore_ascii_case(b"for:")
            .then_some(("Assignee:", 4))
    });
    (apply(q, &found), !found.is_empty())
}

/// `normalize_search`, saying so on stderr when it changed the query.
pub fn search_query(q: &str) -> String {
    let (query, changed) = normalize_search(q);
    if changed {
        eprintln!(
            "note: searching \"Assignee:\" for \"for:\", which YouTrack understands in every language"
        );
    }
    query
}

/// The ways to write a command with "for <user>" as "Assignee <user>" and "in <project>" as
/// "Project <project>", in the order to try them: fewest rewrites first, a "for" before an "in",
/// then left to right. For a command YouTrack rejected as written.
pub fn command_rewrites(c: &str) -> Vec<String> {
    /// With more keywords, only every "for", every "in" and all of them are tried.
    const MAX_COMBINED: usize = 4;
    let mut found = spans(c, |word| match word.to_lowercase().as_str() {
        "for" => Some(("Assignee", word.len())),
        "in" => Some(("Project", word.len())),
        _ => None,
    });
    found.sort_by_key(|s| (s.field, s.start));
    let sets: Vec<Vec<usize>> = if found.len() <= MAX_COMBINED {
        let picked = |mask: usize| (0..found.len()).filter(move |i| mask & (1 << i) != 0);
        let mut sets: Vec<Vec<usize>> =
            (1..1 << found.len()).map(|m| picked(m).collect()).collect();
        sets.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        sets
    } else {
        let ins = found.partition_point(|s| s.field == "Assignee");
        vec![
            (0..ins).collect(),
            (ins..found.len()).collect(),
            (0..found.len()).collect(),
        ]
    };
    let mut out = vec![];
    for set in sets.iter().filter(|s| !s.is_empty()) {
        let mut pick: Vec<&Span> = set.iter().map(|i| &found[*i]).collect();
        pick.sort_by_key(|s| s.start);
        let written = apply(c, pick);
        if !out.contains(&written) {
            out.push(written);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_for_as_a_keyword_it_is_rewritten_outside_braces_and_quotes() {
        for (q, want) in [
            ("for: me", "Assignee: me"),
            ("(for: me or FOR: jroe)", "(Assignee: me or Assignee: jroe)"),
            (
                "for:{John Doe} summary: {x for: y}",
                "Assignee:{John Doe} summary: {x for: y}",
            ),
        ] {
            assert_eq!(normalize_search(q), (want.into(), true));
        }
        for same in [
            "\"for: me\" project: APP",
            "xfor: me",
            "-for: me",
            "for: ",
            "año",
        ] {
            assert_eq!(normalize_search(same), (same.into(), false));
        }
    }

    #[test]
    fn given_command_keywords_it_tries_the_fewest_rewrites_first() {
        assert_eq!(
            command_rewrites("State In Progress for me"),
            [
                "State In Progress Assignee me",
                "State Project Progress for me",
                "State Project Progress Assignee me",
            ]
        );
        assert_eq!(
            command_rewrites("in A in B in C for x for y"),
            [
                "in A in B in C Assignee x Assignee y",
                "Project A Project B Project C for x for y",
                "Project A Project B Project C Assignee x Assignee y",
            ]
        );
        assert!(command_rewrites("Fixed for").is_empty());
        assert!(command_rewrites("summary {in APP}").is_empty());
    }
}
