//! --jq: filters JSON as gh does with gojq v0.12.20.
//!
//! This is a port of gojq (Copyright (c) 2019-2026 itchyny, MIT; see NOTICE): its results, the order
//! of object keys, the format of numbers and the text of errors are part of ytrack's output. Integers
//! have any size, as there.

mod big;
mod builtins;
mod compile;
mod dates;
mod eval;
mod json;
mod parser;
mod regex;
mod value;

use std::cell::{Cell, RefCell};

use crate::fault::{Fault, Result, quoted};
use crate::output::Io;

use compile::Compiler;
use eval::{Item, Machine, Run, Stop};
use json::marshal;
use parser::{Parser, SyntaxError};
use value::Val::{self, Bool, Float, Null, Str};

pub use dates::{DAYS, MONTHS, Time, days, local_zone};
pub use json::{Escape, Json, Reader, prettify, quote};
pub use regex::Regex;
pub use value::{Val as Value, to_bytes};

/// Runs the query on a JSON document and prints each result, a scalar as plain text.
pub fn filter(doc: &[u8], query: &str, io: &Io) -> Result<()> {
    let other = |msg: String| Fault::Other(msg);
    // Queries nest deeper than a normal stack allows, as in a long recurse; the pages of a stack
    // are only used when they are reached.
    let run = |size: usize| {
        std::thread::scope(|s| {
            let work = std::thread::Builder::new().stack_size(size);
            let work = work.spawn_scoped(s, || {
                let marker = 0u8;
                let floor = (&raw const marker as usize).saturating_sub(size - size / 8);
                execute(doc, query, io, floor)
            })?;
            Ok(work.join())
        })
    };
    let done: std::io::Result<_> = run(1 << 30).or_else(|_| run(8 << 20));
    match done {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(other("the query crashed".into())),
        Err(e) => Err(other(format!("cannot start a thread: {e}"))),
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
    if let Some(path) = &parsed.import {
        let why = format!("cannot load module: {}", quoted(path));
        return Err(Fault::Other(why));
    }
    let mut compiler = Compiler::default();
    let code = compiler
        .compile(&parsed.query, &mut vec![])
        .map_err(Fault::Other)?;
    let input = Reader::document(doc)
        .and_then(Json::decode)
        .map_err(Fault::Other)?;
    let machine = Machine {
        functions: compiler.functions.into_inner(),
        labels: Cell::new(0),
        floor,
        regexes: RefCell::default(),
    };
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
    let mut stop = match result {
        Ok(()) => return Ok(()),
        Err(stop) => stop,
    };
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
