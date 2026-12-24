//! --jq: filters JSON as gh does with gojq v0.12.20.
//!
//! This is a port of gojq (Copyright (c) 2019-2026 itchyny, MIT; see NOTICE): its results, the order
//! of object keys, the format of numbers and the text of errors are part of ytrack's output. Integers
//! have any size, as there. gojq's own test cases run in tests.rs, and test/parity compares hundreds
//! of queries with the Go build. The known differences:
//!
//! - Trigonometric, hyperbolic, exponential, gamma, error and Bessel functions may differ in the
//!   last digits.
//! - Recursion that is not in last place fails past some 200,000 levels, where gojq uses the heap.
//! - A regular expression knows the usual Unicode classes and scripts (regex.rs), not all of them.

mod big;
mod builtins;
mod compile;
mod dates;
mod eval;
mod json;
mod parser;
mod regex;
#[cfg(test)]
mod tests;
mod value;

use std::cell::{Cell, RefCell};

use crate::fault::{Fault, Result, quoted};
use crate::output::Io;

use compile::{Code, Compiler};
use eval::{Item, Machine, Run, Stop};
use json::marshal;
use parser::{Parsed, Parser, SyntaxError};
use value::Val::{self, Bool, Float, Null, Str};

pub use dates::{DAYS, MONTHS, Time, days, local_zone};
pub use json::{Escape, Json, Reader, prettify, quote};
pub use regex::Regex;
pub use value::{Val as Value, decimal, float_text, shortest, to_bytes};

/// Runs the query on a JSON document and prints each result, a scalar as plain text.
pub fn filter(doc: &[u8], query: &str, io: &Io) -> Result<()> {
    deep(|floor| execute(doc, query, io, floor))
}

/// Runs `work` with a stack that a long recursion does not fill; its pages are only used when they
/// are reached. `work` gets the lowest address it may use.
pub fn deep<T: Send>(work: impl Fn(usize) -> Result<T> + Sync) -> Result<T> {
    let run = |size: usize| {
        std::thread::scope(|s| {
            let thread = std::thread::Builder::new().stack_size(size);
            let thread = thread.spawn_scoped(s, || {
                let marker = 0u8;
                work((&raw const marker as usize).saturating_sub(size - size / 8))
            })?;
            Ok::<_, std::io::Error>(thread.join())
        })
    };
    match run(1 << 30).or_else(|_| run(8 << 20)) {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(Fault::Other("the query crashed".into())),
        Err(e) => Err(Fault::Other(format!("cannot start a thread: {e}"))),
    }
}

/// gh's message for a query that does not parse, with a caret under the place.
fn syntax_message(query: &str, e: &SyntaxError) -> String {
    let mut offset = e.offset.saturating_sub(e.token.len());
    let mut lines = query.split('\n').enumerate().peekable();
    let (mut line, mut text) = (1, "");
    while let Some((i, t)) = lines.next() {
        (line, text) = (i + 1, t);
        if offset <= t.len() || lines.peek().is_none() {
            break;
        }
        offset -= t.len() + 1;
    }
    let column = offset + 1;
    format!(
        "failed to parse jq expression (line {line}, column {column})\n    {text}\n    {:>column$}  {}",
        '^', e.msg
    )
}

fn execute(doc: &[u8], query: &str, io: &Io, floor: usize) -> Result<()> {
    let parsed = Parser::new(query)
        .program()
        .map_err(|e| Fault::Other(syntax_message(query, &e)))?;
    let (code, machine) = prepare(&parsed, floor).map_err(Fault::Other)?;
    let input = Reader::document(doc)
        .and_then(Json::decode)
        .map_err(Fault::Other)?;
    // Not freed value by value at the end: the process is about to exit.
    let _kept = std::mem::ManuallyDrop::new(input.clone());
    let mut buffer = vec![];
    let result = machine.eval(&code, &None, Item::plain(input), &mut |x| {
        emit(&mut buffer, &x.v, io)?;
        if buffer.len() > 1 << 16 {
            crate::output::print(&buffer).map_err(Stop::Output)?;
            buffer.clear();
        }
        Ok(())
    });
    crate::output::print(&buffer)?;
    result.or_else(ended)
}

/// Resolves a parsed query for running.
fn prepare(parsed: &Parsed, floor: usize) -> std::result::Result<(Code, Machine), String> {
    if let Some(path) = &parsed.import {
        return Err(format!("cannot load module: {}", quoted(path)));
    }
    let mut compiler = Compiler::default();
    let code = compiler.compile(&parsed.query, &mut vec![])?;
    let machine = Machine {
        functions: compiler.functions.into_inner(),
        labels: Cell::new(0),
        floor,
        regexes: RefCell::default(),
    };
    Ok((code, machine))
}

/// What a query that stopped early means for the command.
fn ended(mut stop: Stop) -> Result<()> {
    while let Stop::Beyond(e) = stop {
        stop = *e;
    }
    match stop {
        Stop::Error(e) => Err(Fault::Other(e.message())),
        Stop::Halt(None) => Ok(()),
        Stop::Halt(Some(v)) => Err(Fault::Other(format!("halt error: {}", v.string()))),
        Stop::Output(f) => Err(f),
        Stop::Break(_) | Stop::Beyond(_) => Err(Fault::Other("label not defined".into())),
    }
}

/// A scalar of a JSON document as gh prints it: no quotes, and two decimals for a fraction.
pub fn plain(v: &Val) -> Option<Vec<u8>> {
    Some(match v {
        Str(s) => to_bytes(s),
        Float(f) if f.is_infinite() => (if *f > 0.0 { "+Inf" } else { "-Inf" }).into(),
        Float(f) if f.trunc() == *f => format!("{f:.0}").into(),
        Float(f) => format!("{f:.2}").into(),
        Null => vec![],
        Bool(b) => b.to_string().into(),
        _ => return None,
    })
}

fn emit(out: &mut Vec<u8>, v: &Val, io: &Io) -> Run {
    if let Some(text) = plain(v) {
        out.extend(text);
        out.push(b'\n');
        return Ok(());
    }
    let indent = if io.out_tty { "  " } else { "" };
    let mut text = String::new();
    marshal(&mut text, v).map_err(|e| Stop::Output(Fault::Other(e)))?;
    if !io.color && !io.out_tty {
        // Go reads the text again, which has a limit; twice that many bytes are needed to reach it.
        if text.len() > 20_000 {
            Reader::document(text.as_bytes()).map_err(|e| Stop::Output(Fault::Other(e)))?;
        }
        out.extend(text.as_bytes());
        out.push(b'\n');
        return Ok(());
    }
    let mut pretty = String::new();
    let doc = Reader::document(text.as_bytes()).map_err(|e| Stop::Output(Fault::Other(e)))?;
    let how = if io.color { Escape::Go } else { Escape::Html };
    prettify(&mut pretty, &doc, indent, io.color, how, 0);
    out.extend(pretty.as_bytes());
    out.push(b'\n');
    Ok(())
}
