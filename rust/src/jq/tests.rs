//! gojq's own test cases (testdata/gojq-v0.12.20.yaml), run by this port.
//!
//! Cases about gojq's command line, such as its flags, colors, modules and YAML, are skipped with a
//! reason: only its language is ported.

use std::collections::BTreeMap;

use saphyr::{LoadableYamlNode, Yaml};

use super::eval::{Item, Stop};
use super::json::Reader;
use super::value::Val;
use super::{deep, ended, prepare, syntax_message};
use crate::fault::Fault;

const CASES: &str = include_str!("testdata/gojq-v0.12.20.yaml");

/// Where this port answers differently, and why.
const DIFFERENT: &[(&str, &str)] = &[];

struct Case {
    name: String,
    query: String,
    inputs: Vec<Val>,
    compact: bool,
    raw: bool,
    join: bool,
    expected: String,
    error: String,
}

/// The case, or why it does not test the language.
fn read(y: &Yaml) -> Result<Case, &'static str> {
    let text = |key: &str| {
        let v = y.as_mapping_get(key).and_then(|v| v.as_str());
        v.unwrap_or_default().to_string()
    };
    let mut case = Case {
        name: text("name"),
        query: String::new(),
        inputs: vec![],
        compact: false,
        raw: false,
        join: false,
        expected: text("expected"),
        error: text("error"),
    };
    if y.as_mapping_get("env").is_some() {
        return Err("sets the environment");
    }
    let (mut null, mut slurp) = (false, false);
    let mut words = vec![];
    let args = y.as_mapping_get("args").and_then(|a| a.as_sequence());
    for a in args.into_iter().flatten() {
        let a = a.as_str().unwrap_or_default();
        match a {
            "--compact-output" => case.compact = true,
            "--raw-output" => case.raw = true,
            "--join-output" => (case.raw, case.join) = (true, true),
            "--null-input" => null = true,
            "--slurp" => slurp = true,
            a if a.len() > 1 && a.starts_with('-') && words.is_empty() => {
                for flag in a[1..].chars() {
                    match flag {
                        'c' => case.compact = true,
                        'r' => case.raw = true,
                        'j' => (case.raw, case.join) = (true, true),
                        'n' => null = true,
                        's' => slurp = true,
                        _ => return Err("a flag of gojq's command line"),
                    }
                }
            }
            a => words.push(a.to_string()),
        }
    }
    let [query] = &words[..] else {
        return Err("no query, or more arguments");
    };
    case.query.clone_from(query);
    let own = [
        "input",
        "debug",
        "stderr",
        "$ARGS",
        "$__prog_args",
        "get_search_list",
    ];
    if own.iter().any(|f| query.contains(f)) {
        return Err("reads inputs or uses a function of gojq's command line");
    }
    if query.contains("import ") || query.contains("include ") || query.contains("modulemeta") {
        return Err("modules");
    }
    if query.contains("localtime") {
        return Err("needs gojq's test time zone");
    }
    if null {
        case.inputs.push(Val::Null);
        return Ok(case);
    }
    let input = text("input");
    let mut reader = Reader::new(input.as_bytes());
    while reader.peek().is_some() {
        let doc = reader.value(0).and_then(|j| j.literal());
        case.inputs
            .push(doc.map_err(|_| "an input that is not JSON")?);
    }
    if slurp {
        case.inputs = vec![Val::Arr(case.inputs.into())];
    }
    Ok(case)
}

/// What gojq's command line prints: the results, and the error.
fn run(case: &Case, floor: usize) -> (String, String) {
    let parsed = match super::Parser::new(&case.query).program() {
        Ok(p) => p,
        Err(e) => {
            let shown = syntax_message(&case.query, &e);
            let at = shown.find("^  ").unwrap_or(0);
            return (String::new(), shown[at..].to_string() + "\n");
        }
    };
    let (code, machine) = match prepare(&parsed, floor) {
        Ok(ready) => ready,
        Err(e) => return (String::new(), format!("compile error: {e}\n")),
    };
    let (mut out, mut errors) = (String::new(), String::new());
    for input in &case.inputs {
        let done = machine.eval(&code, &None, Item::plain(input.clone()), &mut |x| {
            match &x.v {
                Val::Str(s) if case.raw => out.push_str(s),
                v if case.compact => out.push_str(&v.text()),
                v => indent(&mut out, v, 0),
            }
            if !case.join {
                out.push('\n');
            }
            Ok(())
        });
        match done {
            Err(Stop::Halt(Some(Val::Str(s)))) => return (out, errors + &s),
            Err(Stop::Halt(Some(v))) => return (out, errors + &v.text() + "\n"),
            Err(Stop::Halt(None)) => return (out, errors),
            Err(stop) => {
                if let Err(Fault::Other(e)) = ended(stop) {
                    errors += &format!("{e}\n");
                }
            }
            Ok(()) => {}
        }
    }
    (out, errors)
}

/// gojq's indented output.
fn indent(out: &mut String, v: &Val, depth: usize) {
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    match v {
        Val::Arr(items) if !items.is_empty() => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, depth + 1);
                indent(out, v, depth + 1);
            }
            line(out, depth);
            out.push(']');
        }
        Val::Obj(m) if !m.is_empty() => {
            out.push('{');
            for (i, (k, v)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, depth + 1);
                out.push_str(&Val::Str(k.clone()).text());
                out.push_str(": ");
                indent(out, v, depth + 1);
            }
            line(out, depth);
            out.push('}');
        }
        v => out.push_str(&v.text()),
    }
}

#[test]
fn given_gojqs_own_cases_it_answers_as_gojq() {
    let report = deep(|floor| {
        let docs = Yaml::load_from_str(CASES).map_err(|e| Fault::Other(e.to_string()))?;
        let cases = docs.first().and_then(|d| d.as_sequence());
        let (mut passed, mut failed) = (0, vec![]);
        let mut skipped: BTreeMap<&str, usize> = BTreeMap::new();
        for y in cases.into_iter().flatten() {
            let case = match read(y) {
                Ok(c) => c,
                Err(why) => {
                    *skipped.entry(why).or_default() += 1;
                    continue;
                }
            };
            if let Some((_, why)) = DIFFERENT.iter().find(|(name, _)| *name == case.name) {
                *skipped.entry(why).or_default() += 1;
                continue;
            }
            let (out, errors) = run(&case, floor);
            let right = if case.error.is_empty() {
                errors.is_empty()
            } else if errors.starts_with("^  ") {
                case.error.ends_with(&errors)
            } else {
                errors.starts_with(&case.error) || errors.ends_with(&case.error)
            };
            if right && out == case.expected {
                passed += 1;
            } else {
                failed.push(format!(
                    "{}: {}\n  got  {out:?} {errors:?}\n  want {:?} {:?}",
                    case.name, case.query, case.expected, case.error
                ));
            }
        }
        Ok((passed, skipped, failed))
    });
    let (passed, skipped, failed) = report.expect("the cases can be read");
    println!("{passed} passed, skipped: {skipped:#?}");
    assert!(
        failed.is_empty(),
        "{} failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
    assert!(passed > 600, "only {passed} cases ran");
}
