//! The command tree (see spec.rs), pflag-compatible flag parsing and "did you mean" suggestions.

use std::collections::HashMap;

use serde::Deserialize;

use crate::fault::quoted;
use crate::spec::spec_json;

#[derive(Deserialize)]
pub struct FlagSpec {
    pub name: String,
    pub short: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub def: String,
    pub no_opt: String,
    pub hidden: bool,
}

#[derive(Deserialize)]
pub struct CmdSpec {
    pub path: String,
    pub aliases: Vec<String>,
    pub suggest_for: Vec<String>,
    pub hidden: bool,
    pub runnable: bool,
    /// The fewest and the most arguments it accepts.
    pub args: (usize, Option<usize>),
    pub subs: Vec<String>,
    pub flags: Vec<FlagSpec>,
    pub notes: HashMap<String, String>,
    pub help: String,
}

pub fn load_spec(path: &str) -> Option<CmdSpec> {
    serde_json::from_str(spec_json(path)?).ok()
}

pub fn command_path(path: &str) -> String {
    below("ytrack", path).trim_end().to_string()
}

fn below(path: &str, word: &str) -> String {
    if path.is_empty() {
        word.to_string()
    } else {
        format!("{path} {word}")
    }
}

impl CmdSpec {
    fn flag(&self, name: &str) -> Option<usize> {
        self.flags.iter().position(|f| f.name == name)
    }

    /// The subcommand called or aliased `name`.
    pub fn child(&self, name: &str) -> Option<CmdSpec> {
        if self.subs.iter().any(|s| s == name) {
            return load_spec(&below(&self.path, name));
        }
        self.subs
            .iter()
            .filter_map(|s| load_spec(&below(&self.path, s)))
            .find(|s| s.aliases.iter().any(|a| a == name))
    }

    /// Whether the flag word `w` takes the next word as its value.
    pub fn takes_next(&self, w: &str) -> bool {
        let named = |f: &&FlagSpec| {
            w.strip_prefix("--") == Some(&f.name)
                || (!f.short.is_empty() && w.strip_prefix('-') == Some(&f.short))
        };
        self.flags
            .iter()
            .find(named)
            .is_some_and(|f| f.no_opt.is_empty())
    }
}

/// Parsed flag values by name, in the order given, plus the positional arguments.
pub struct Parsed {
    values: HashMap<String, Vec<String>>,
    pub args: Vec<String>,
    pub spec: CmdSpec,
}

/// Why a flag did not parse. `unknown` is the name of an unknown long flag.
pub struct FlagFault {
    pub msg: String,
    pub unknown: Option<String>,
    pub args: Vec<String>,
}

fn is_true(s: &str) -> bool {
    matches!(s, "1" | "t" | "T" | "true" | "TRUE" | "True")
}

fn is_false(s: &str) -> bool {
    matches!(s, "0" | "f" | "F" | "false" | "FALSE" | "False")
}

impl Parsed {
    /// Positional arguments must be `n`, else a usage error says `msg`.
    pub fn exact_args(&self, n: usize, msg: &str) -> crate::fault::Result<()> {
        if self.args.len() == n {
            Ok(())
        } else {
            crate::fault::usage(msg)
        }
    }

    /// Whether Go's cobra would go on to run the command with these arguments. Each command still
    /// words its own error for the others.
    pub fn accepted(&self) -> bool {
        let (n, (least, most)) = (self.args.len(), self.spec.args);
        let number = |s: &String| s.parse::<i64>().is_ok();
        // `issue view APP-1 --comments 12`: the number is an argument.
        let comments = self.spec.path == "issue view"
            && n == 2
            && self.values.contains_key("comments")
            && self.text("comments") == "true"
            && self.args.iter().filter(|a| number(a)).count() == 1;
        self.spec.runnable && (comments || (n >= least && most.is_none_or(|m| n <= m)))
    }

    pub fn no_args(&self) -> crate::fault::Result<()> {
        match self.args.first() {
            None => Ok(()),
            Some(arg) => crate::fault::usage(format!(
                "unexpected argument {} for {}",
                crate::fault::quoted(arg),
                crate::fault::quoted(&command_path(&self.spec.path))
            )),
        }
    }

    pub fn changed(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    /// The last value given for a flag, else its default.
    pub fn text(&self, name: &str) -> &str {
        match self.values.get(name) {
            Some(v) => v.last().map_or("", String::as_str),
            None => self.spec.flag(name).map_or("", |i| &self.spec.flags[i].def),
        }
    }

    pub fn on(&self, name: &str) -> bool {
        is_true(self.text(name))
    }

    pub fn int(&self, name: &str) -> i64 {
        self.text(name).parse().unwrap_or(0)
    }

    pub fn list(&self, name: &str) -> &[String] {
        self.values.get(name).map_or(&[], Vec::as_slice)
    }

    fn fault<T>(&self, msg: String) -> Result<T, FlagFault> {
        Err(FlagFault {
            msg,
            unknown: None,
            args: self.args.clone(),
        })
    }

    fn set(&mut self, flag: usize, value: &str) -> Result<(), FlagFault> {
        let f = &self.spec.flags[flag];
        let why = match f.kind.as_str() {
            // `issue view --comments` also takes a number.
            "bool" if f.name == "comments" && !is_true(value) && !is_false(value) => {
                match value.parse::<i64>() {
                    Ok(0..) => "",
                    _ => "use a number of comments, 0 or more",
                }
            }
            "bool" if !is_true(value) && !is_false(value) => "must be true or false",
            "int" if value.parse::<i64>().is_err() => "must be an integer",
            _ => "",
        };
        if !why.is_empty() {
            let label = if f.short.is_empty() {
                format!("--{}", f.name)
            } else {
                format!("-{}, --{}", f.short, f.name)
            };
            return self.fault(format!(
                "invalid argument {} for {} flag: {why}",
                quoted(value),
                quoted(&label)
            ));
        }
        let all = self.values.entry(f.name.clone()).or_default();
        if f.kind == "stringSlice" {
            all.extend(
                value
                    .split(',')
                    .filter(|_| !value.is_empty())
                    .map(String::from),
            );
        } else {
            all.push(value.to_string());
        }
        Ok(())
    }

    pub fn parse(spec: CmdSpec, words: &[String]) -> Result<Parsed, FlagFault> {
        let mut p = Parsed {
            values: HashMap::new(),
            args: vec![],
            spec,
        };
        let mut words = words.iter();
        while let Some(w) = words.next() {
            if w == "--" {
                p.args.extend(words.cloned());
                break;
            }
            if let Some(body) = w.strip_prefix("--") {
                let (name, given) = body
                    .split_once('=')
                    .map_or((body, None), |(n, v)| (n, Some(v)));
                if name.is_empty() || name.starts_with('-') {
                    return p.fault(format!("bad flag syntax: {w}"));
                }
                let Some(f) = p.spec.flag(name) else {
                    return Err(FlagFault {
                        msg: format!("unknown flag: --{name}"),
                        unknown: Some(name.into()),
                        args: p.args,
                    });
                };
                let no_opt = p.spec.flags[f].no_opt.clone();
                match given {
                    Some(v) => p.set(f, v)?,
                    None if !no_opt.is_empty() => p.set(f, &no_opt)?,
                    None => match words.next() {
                        Some(v) => p.set(f, v)?,
                        None => return p.fault(format!("flag needs an argument: --{name}")),
                    },
                }
                continue;
            }
            let Some(shorts) = w.strip_prefix('-').filter(|s| !s.is_empty()) else {
                p.args.push(w.clone());
                continue;
            };
            let mut rest = shorts;
            while let Some(c) = rest.chars().next() {
                // pflag names what is left of the word, not all of it.
                let left = rest;
                rest = &rest[c.len_utf8()..];
                let Some(f) = p.spec.flags.iter().position(|f| f.short.starts_with(c)) else {
                    return p.fault(format!("unknown shorthand flag: '{c}' in -{left}"));
                };
                let no_opt = p.spec.flags[f].no_opt.clone();
                if let Some(v) = rest.strip_prefix('=') {
                    p.set(f, v)?;
                } else if !no_opt.is_empty() {
                    p.set(f, &no_opt)?;
                    continue;
                } else if !rest.is_empty() {
                    p.set(f, rest)?;
                } else {
                    match words.next() {
                        Some(v) => p.set(f, v)?,
                        None => {
                            return p.fault(format!("flag needs an argument: '{c}' in -{left}"));
                        }
                    }
                }
                break;
            }
        }
        Ok(p)
    }
}

/// The real command for a path agents guess. A leading "=" is a whole command line.
fn guess(path: &str) -> Option<&'static str> {
    Some(match path {
        "comment" | "comments" => "issue comment",
        "time" | "times" | "timetrack" | "timetracking" | "time-tracking" | "spent-time"
        | "worklog" | "worklogs" | "issue time" => "work-item",
        "log" | "work-item log" => "work-item add",
        "login" => "auth login",
        "logout" => "auth logout",
        "whoami" | "auth whoami" => "auth status",
        "search" | "issue search" | "issue find" | "issue ls" => "issue list",
        "project list" | "project ls" => "=api /admin/projects --fields shortName,name --paginate",
        "issue show" | "issue get" => "issue view",
        "issue new" => "issue create",
        "issue update" => "issue edit",
        "issue rm" => "issue delete",
        "issue history" => "issue activities",
        "work-item ls" => "work-item list",
        "work-item rm" => "work-item delete",
        "tag ls" => "tag list",
        "query ls" => "query list",
        _ => return None,
    })
}

/// Edit distance in bytes; with `swaps`, exchanging two neighbours is one edit.
fn distance(a: &str, b: &str, swaps: bool) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if swaps && i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}

/// Subcommands at most two edits away or starting with what was typed, and SuggestFor entries.
fn near_commands(spec: &CmdSpec, typed: &str) -> Vec<String> {
    let typed = typed.to_lowercase();
    let near = |sub: &&String| {
        let Some(s) = load_spec(&below(&spec.path, sub)).filter(|s| !s.hidden) else {
            return false;
        };
        let name = sub.to_lowercase();
        distance(&typed, &name, false) <= 2
            || name.starts_with(&typed)
            || s.suggest_for.iter().any(|x| x.to_lowercase() == typed)
    };
    spec.subs.iter().filter(near).cloned().collect()
}

/// Walks the words after a suggestion down the tree; None when the start is not a command.
fn follow(start: String, words: &[String]) -> Option<String> {
    let mut path = start;
    for w in words {
        match guess(&below(&path, w)) {
            Some(g) if g.starts_with('=') => return Some(format!("ytrack {}", &g[1..])),
            Some(g) => path = g.into(),
            None => {
                let spec = load_spec(&path)?;
                if let Some(next) = spec.child(w) {
                    path = next.path;
                } else if let Some(next) = near_commands(&spec, w).first() {
                    path = below(&path, next);
                } else {
                    break;
                }
            }
        }
    }
    load_spec(&path).map(|_| command_path(&path))
}

/// Up to three command lines probably meant by `words` after the command at `path`.
pub fn suggest_commands(path: &str, words: &[String]) -> Vec<String> {
    let Some((first, rest)) = words.split_first() else {
        return vec![];
    };
    let starts = match guess(&below(path, first)) {
        Some(g) if g.starts_with('=') => return vec![format!("ytrack {}", &g[1..])],
        Some(g) => vec![g.to_string()],
        None => load_spec(path).map_or(vec![], |s| {
            near_commands(&s, first)
                .iter()
                .map(|n| below(path, n))
                .collect()
        }),
    };
    let mut out: Vec<String> = vec![];
    for line in starts.into_iter().filter_map(|s| follow(s, rest)) {
        if !out.contains(&line) {
            out.push(line);
        }
    }
    out.truncate(3);
    out
}

/// Explains a number after a flag that takes none, such as `--web 3` or `--web=3`, whose error is
/// about something else: names the number flags of the same idea. "" when there is none.
pub fn number_hint(spec: &CmdSpec, words: &[String]) -> String {
    let number = |s: &str| s.parse::<i64>().is_ok();
    let flag = |name: &str| spec.flag(name).map(|i| &spec.flags[i]);
    for (i, w) in words.iter().enumerate() {
        if w == "--" {
            break;
        }
        let before = i.checked_sub(1).map_or("", |i| words[i].as_str());
        let value = flag(before.strip_prefix("--").unwrap_or(before))
            .is_some_and(|f| f.kind != "bool" && !before.contains('='));
        let Some(name) = w.strip_prefix("--").filter(|_| !value) else {
            continue;
        };
        let next = words.get(i + 1).map_or("", String::as_str);
        let (name, n) = name.split_once('=').unwrap_or((name, next));
        // `issue view --comments 12` is valid.
        if !number(n) || name == "comments" || flag(name).is_none_or(|f| f.kind != "bool") {
            continue;
        }
        let mut hint = format!("--{name} takes no value");
        for f in &spec.flags {
            if f.kind == "int"
                && f.name
                    .strip_prefix(name)
                    .is_some_and(|r| r.starts_with('-'))
            {
                hint += &format!("; for a number use --{} {n}", f.name);
            }
        }
        return hint;
    }
    String::new()
}

/// Up to three flags close to an unknown one, or the guesses the command declares for it.
pub fn suggest_flags(spec: &CmdSpec, name: &str) -> Vec<String> {
    if let Some(g) = spec.notes.get(&format!("flag-guess:{name}")) {
        return g.split('\n').map(String::from).collect();
    }
    let near = |f: &&FlagSpec| {
        let n = f.name.as_str();
        let edits = name.len().min(n.len()) / 3;
        !f.hidden
            && ((name.len() >= 2 && n.starts_with(name))
                || (name.len() >= 3 && n.contains(name))
                || (n.len() >= 3 && name.contains(n))
                || (edits > 0 && distance(n, name, true) <= edits.min(2)))
    };
    spec.flags
        .iter()
        .filter(near)
        .take(3)
        .map(|f| format!("--{}", f.name))
        .collect()
}
