//! gojq's functions that are not written in jq.

use std::collections::BTreeMap;
use std::rc::Rc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::fault::quoted;

use super::big::Big;
use super::compile::{BUILTINS, NATIVES, format_function};
use super::eval::Machine;
use super::json::{END, Reader};
use super::parser::valid_number;
use super::value::Val::{self, *};
use super::value::*;
use super::{dates, regex};

pub fn index(v: &Val, k: &Val) -> Answer {
    let expected =
        |what: &str, got: &Val| throw(format!("expected {what} but got: {}", got.typed()));
    match k {
        Str(k) => match v {
            Null => Ok(Null),
            Obj(m) => Ok(m.get(k).cloned().unwrap_or_default()),
            v => expected("an object", v),
        },
        Int(_) | Long(_) | Float(_) | Lit(_) => {
            let i = k.int().unwrap_or_default();
            match v {
                Null => Ok(Null),
                Arr(items) => Ok(usize::try_from(clamp(i, -1, items.len()))
                    .ok()
                    .and_then(|i| items.get(i).cloned())
                    .unwrap_or_default()),
                Str(s) => Ok(usize::try_from(clamp(i, -1, s.chars().count()))
                    .ok()
                    .and_then(|i| s.chars().nth(i))
                    .map_or(Null, |c| c.to_string().into())),
                v => expected("an array", v),
            }
        }
        Arr(xs) => match v {
            Null => Ok(Null),
            Arr(items) => Ok(positions(items, xs)),
            v => expected("an array", v),
        },
        Obj(m) => {
            if let Null = v {
                return Ok(Null);
            }
            let (Some(start), Some(end)) = (m.get("start"), m.get("end")) else {
                return expected("\"start\" and \"end\" for slicing", k);
            };
            slice(v, end, start)
        }
        k => match v {
            Arr(_) => expected("a number for indexing an array", k),
            Str(_) => expected("a number for indexing a string", k),
            _ => expected("a string for object key", k),
        },
    }
}

/// A position from the start, a negative one counted from the end, within least..=len.
pub fn clamp(i: i64, least: i64, len: usize) -> i64 {
    let len = len as i64;
    let i = if i < 0 { i.saturating_add(len) } else { i };
    i.clamp(least, len.max(least))
}

pub fn slice(v: &Val, end: &Val, start: &Val) -> Answer {
    match v {
        Null => Ok(Null),
        Arr(items) => {
            let (a, b) = span(items.len(), end, start, "an array")?;
            if (a, b) == (0, items.len()) {
                return Ok(v.clone());
            }
            Ok(arr(items[a..b].to_vec()))
        }
        Str(s) => {
            let (a, b) = span(s.chars().count(), end, start, "a string")?;
            Ok(s.chars().skip(a).take(b - a).collect::<String>().into())
        }
        v => throw(format!("expected an array but got: {}", v.typed())),
    }
}

pub fn span(
    len: usize,
    end: &Val,
    start: &Val,
    what: &str,
) -> std::result::Result<(usize, usize), Thrown> {
    let bound = |v: &Val, up: bool| match v.num() {
        Some(Num::F(f)) if up && ((-1.0 < f && f < 0.0) || f.is_nan()) => Ok(i64::MAX),
        Some(Num::F(f)) => Ok(Float(if up { f.ceil() } else { f.floor() })
            .int()
            .unwrap_or_default()),
        Some(_) => Ok(v.int().unwrap_or_default()),
        None => throw(format!(
            "expected a number for indexing {what} but got: {}",
            v.typed()
        )),
    };
    let a = match start {
        Null => 0,
        v => clamp(bound(v, false)?, 0, len),
    };
    let b = match end {
        Null => len as i64,
        v => clamp(bound(v, true)?, a, len),
    };
    Ok((a as usize, b as usize))
}

pub fn find_from(items: &[Val], xs: &[Val]) -> impl DoubleEndedIterator<Item = usize> {
    let ends = if xs.is_empty() {
        0
    } else {
        (items.len() + 1).saturating_sub(xs.len())
    };
    (0..ends).filter(move |i| xs.iter().zip(&items[*i..]).all(|(a, b)| same(b, a)))
}

pub fn positions(items: &[Val], xs: &[Val]) -> Val {
    arr(find_from(items, xs).map(int).collect())
}

pub fn getpath(v: &Val, path: &Val) -> Answer {
    let Arr(keys) = path else {
        return refuse1("getpath", v, path);
    };
    let mut at = v.clone();
    for k in keys.iter() {
        at = match index(&at, k) {
            Ok(v) => v,
            Err(e) => {
                let call = format!("getpath({})", path.preview());
                return failed(&call, v, &e.message());
            }
        };
    }
    Ok(at)
}

pub fn setpath(v: Val, path: &Val, new: Val) -> Answer {
    let Arr(keys) = path else {
        return refuse1("setpath", &v, path);
    };
    // Taken first: the value is changed in place when nothing else holds it.
    let (shown, set) = (v.preview(), new.preview());
    update(v, keys, new).or_else(|e| {
        throw(format!(
            "setpath({}; {set}) cannot be applied to {shown}: {}",
            path.preview(),
            e.message()
        ))
    })
}

/// Puts `new` at the path in `v`. Gone marks what is there, and creates nothing.
pub fn update(mut v: Val, path: &[Val], new: Val) -> Answer {
    let Some((key, rest)) = path.split_first() else {
        return Ok(new);
    };
    let delete = matches!(new, Gone);
    let wrong = |what: &str, got: &Val| throw(format!("expected {what} but got: {}", got.typed()));
    if let Gone = v {
        if matches!(key, Null | Bool(_) | Arr(_)) {
            return wrong("a string for object key", key);
        }
        return Ok(v);
    }
    match key {
        Str(k) => {
            if let Null = v {
                if delete {
                    return Ok(Null);
                }
                v = obj([]);
            }
            let Obj(m) = &mut v else {
                return wrong("an object", &v);
            };
            if delete && !m.contains_key(k) {
                return Ok(v);
            }
            let m = Rc::make_mut(m);
            let old = m.get_mut(k).map(std::mem::take).unwrap_or_default();
            m.insert(k.clone(), update(old, rest, new)?);
            Ok(v)
        }
        Int(_) | Long(_) | Float(_) | Lit(_) => {
            let i = key.int().unwrap_or_default();
            let was_null = matches!(v, Null);
            if was_null {
                v = arr(vec![]);
            }
            let Arr(items) = &mut v else {
                return wrong("an array", &v);
            };
            let at = clamp(i, -1, items.len());
            if delete && !(0..items.len() as i64).contains(&at) {
                return Ok(if was_null { Null } else { v });
            }
            if at < 0 {
                return throw(format!("array index should not be negative: {i}"));
            }
            if at == items.len() as i64 && i >= 0x2000_0000 {
                return throw(format!("array index too large: {i}"));
            }
            // Past the end, the position is as given.
            let at = if at == items.len() as i64 { i } else { at } as usize;
            let items = Rc::make_mut(items);
            let old = items.get_mut(at).map(std::mem::take).unwrap_or_default();
            let new = update(old, rest, new)?;
            if at >= items.len() {
                items.resize(at + 1, Null);
            }
            items[at] = new;
            Ok(v)
        }
        Obj(m) => {
            let was_null = matches!(v, Null);
            if was_null {
                v = arr(vec![]);
            }
            let Arr(items) = &mut v else {
                return wrong("an array", &v);
            };
            let (Some(start), Some(end)) = (m.get("start"), m.get("end")) else {
                return wrong("\"start\" and \"end\" for slicing", key);
            };
            let (a, b) = span(items.len(), end, start, "an array")?;
            if a == b && delete {
                return Ok(if was_null { Null } else { v });
            }
            match update(arr(items[a..b].to_vec()), rest, new)? {
                Arr(new) => {
                    Rc::make_mut(items).splice(a..b, new.iter().cloned());
                    Ok(v)
                }
                Gone => {
                    Rc::make_mut(items)[a..b].fill(Gone);
                    Ok(v)
                }
                other => wrong("an array", &other),
            }
        }
        key => match v {
            Arr(_) => wrong("a number for indexing an array", key),
            _ => wrong("a string for object key", key),
        },
    }
}

pub fn delpaths(v: Val, paths: &Val) -> Answer {
    let Arr(all) = paths else {
        return refuse1("delpaths", &v, paths);
    };
    if all.is_empty() {
        return Ok(v);
    }
    let mut all = all.to_vec();
    all.sort_by(compare);
    let shown = v.preview();
    let fail = |why: String| {
        let call = format!("delpaths({})", paths.preview());
        throw(format!("{call} cannot be applied to {shown}: {why}"))
    };
    let mut v = v;
    // Marked first and removed at the end, so that positions stay what they were.
    for p in &all {
        let Arr(keys) = p else {
            return fail(format!("expected an array but got: {}", p.typed()));
        };
        v = match update(v, keys, Gone) {
            Ok(v) => v,
            Err(e) => return fail(e.message()),
        };
    }
    Ok(prune(v))
}

pub fn holds_gone(v: &Val) -> bool {
    match v {
        Gone => true,
        Arr(items) => items.iter().any(holds_gone),
        Obj(m) => m.values().any(holds_gone),
        _ => false,
    }
}

pub fn prune(mut v: Val) -> Val {
    if !holds_gone(&v) {
        return v;
    }
    match &mut v {
        Arr(items) => {
            let items = Rc::make_mut(items);
            items.retain(|v| !matches!(v, Gone));
            for v in items {
                *v = prune(std::mem::take(v));
            }
        }
        Obj(m) => {
            let m = Rc::make_mut(m);
            m.retain(|_, v| !matches!(v, Gone));
            for v in m.values_mut() {
                *v = prune(std::mem::take(v));
            }
        }
        _ => return Null,
    }
    v
}

pub fn add(a: &Val, b: &Val) -> Answer {
    Ok(match (a, b) {
        (Str(a), Str(b)) => [&**a, &**b].concat().into(),
        (Arr(a), Arr(b)) if a.is_empty() => Arr(b.clone()),
        (Arr(a), Arr(b)) if b.is_empty() => Arr(a.clone()),
        (Arr(a), Arr(b)) => arr(a.iter().chain(b.iter()).cloned().collect()),
        (Obj(a), Obj(b)) => {
            let mut m = a.clone();
            let all = Rc::make_mut(&mut m);
            all.extend(b.iter().map(|(k, v)| (k.clone(), v.clone())));
            Obj(m)
        }
        (Null, v) | (v, Null) => v.clone(),
        _ => match (a.num(), b.num()) {
            (Some(a), Some(b)) => arith(&a, &b, i64::checked_add, Big::add, |a, b| a + b),
            _ => return mismatch("add", a, b),
        },
    })
}

pub fn mismatch(what: &str, a: &Val, b: &Val) -> Answer {
    throw(format!("cannot {what}: {} and {}", a.typed(), b.typed()))
}

/// The sum of many values, joining strings, arrays and objects in place.
pub fn sum(values: impl Iterator<Item = Val>) -> Answer {
    let mut total = Null;
    let mut text: Option<String> = None;
    for v in values {
        match (&mut total, &v) {
            (_, Null) => continue,
            (Null, Str(s)) => {
                text.get_or_insert_default().push_str(s);
                continue;
            }
            (Arr(a), Arr(b)) => {
                Rc::make_mut(a).extend(b.iter().cloned());
                continue;
            }
            (Obj(a), Obj(b)) => {
                Rc::make_mut(a).extend(b.iter().map(|(k, v)| (k.clone(), v.clone())));
                continue;
            }
            _ => {}
        }
        if let Some(s) = text.take() {
            total = s.into();
        }
        total = add(&total, &v)?;
        if let Str(s) = &total {
            text = Some(s.to_string());
            total = Null;
        }
    }
    Ok(text.map_or(total, Val::from))
}

pub fn merge(a: &Object, b: &Object) -> Val {
    let mut m = (**a).clone();
    for (k, v) in b.iter() {
        let v = match (m.get(k), v) {
            (Some(Obj(a)), Obj(b)) => merge(a, b),
            _ => v.clone(),
        };
        m.insert(k.clone(), v);
    }
    Obj(Rc::new(m))
}

pub fn repeat(s: &str, n: f64) -> Answer {
    if less(n, 0.0) {
        return Ok(Null);
    }
    let times = n.min(f64::from(i32::MAX)) as usize;
    if s.len() as u64 * times as u64 >= i32::MAX as u64 {
        return throw(format!(
            "repeat string result too large: {} * {}",
            Val::from(s).preview(),
            Float(n).preview()
        ));
    }
    Ok(s.repeat(times).into())
}

pub fn split(s: &str, by: &str) -> Val {
    if s.is_empty() {
        return arr(vec![]);
    }
    if by.is_empty() {
        return arr(s.chars().map(|c| c.to_string().into()).collect());
    }
    arr(s.split(by).map(Val::from).collect())
}

pub fn contains(a: &Val, b: &Val) -> std::result::Result<bool, Thrown> {
    Ok(match (a, b) {
        (Str(a), Str(b)) => a.contains(&**b),
        (Arr(a), Arr(b)) => b
            .iter()
            .all(|b| a.iter().any(|a| contains(a, b).unwrap_or(false))),
        (Obj(a), Obj(b)) => {
            a.len() >= b.len()
                && b.iter()
                    .all(|(k, b)| a.get(k).is_some_and(|a| contains(a, b).unwrap_or(false)))
        }
        (Null, Null) => true,
        (Bool(a), Bool(b)) if a == b => true,
        _ => match (a.num(), b.num()) {
            (Some(a @ Num::F(_)), Some(b)) | (Some(a), Some(b @ Num::F(_))) => {
                a.float() == b.float()
            }
            (Some(a), Some(b)) => a.big() == b.big(),
            _ => refuse1("contains", a, b)?,
        },
    })
}

pub fn values_of(v: &Val) -> Option<Vec<Val>> {
    match v {
        Arr(items) => Some(items.to_vec()),
        Obj(m) => Some(m.values().cloned().collect()),
        _ => None,
    }
}

pub fn flatten(out: &mut Vec<Val>, items: &[Val], depth: f64) {
    for v in items {
        match v {
            Arr(own) if depth != 0.0 => flatten(out, own, depth - 1.0),
            v => out.push(v.clone()),
        }
    }
}

/// The items with their keys, sorted by key. `by` is false for sort and unique.
pub fn sorted(name: &str, v: &Val, x: &Val) -> std::result::Result<Vec<(Val, Val)>, Thrown> {
    let Arr(items) = v else {
        return if name.ends_with("_by") {
            refuse1(name, v, x)
        } else {
            refuse(name, v)
        };
    };
    let keys = keys_for(name, v, x)?;
    let mut all: Vec<(Val, Val)> = keys.into_iter().zip(items.iter().cloned()).collect();
    all.sort_by(|a, b| compare(&a.0, &b.0));
    Ok(all)
}

/// The keys map([f]) computed, one for each item of `v`.
pub fn keys_for(name: &str, v: &Val, x: &Val) -> std::result::Result<Vec<Val>, Thrown> {
    match (v, x) {
        (Arr(items), Arr(keys)) if items.len() == keys.len() => Ok(keys.to_vec()),
        (Arr(_), Arr(_)) => {
            let call = format!("{name}({})", x.preview());
            failed(&call, v, "length mismatch")
        }
        _ => refuse1(name, v, x),
    }
}

pub fn extreme(items: &[Val], keys: &[Val], min: bool) -> Val {
    let mut best = 0;
    for i in 1..keys.len() {
        if compare(&keys[best], &keys[i]).is_gt() == min {
            best = i;
        }
    }
    items.get(best).cloned().unwrap_or_default()
}

/// Joins the cells of @csv, @tsv and @sh.
pub fn row(name: &str, v: &Val, sep: &str, cell: impl Fn(&str) -> String) -> Answer {
    let Arr(items) = v else {
        return refuse(&format!("@{name}"), v);
    };
    let mut out = vec![];
    for v in items.iter() {
        out.push(match v {
            Arr(_) | Obj(_) => {
                return throw(format!(
                    "@{name} cannot format an array including: {}",
                    v.typed()
                ));
            }
            Str(s) => cell(s),
            v => match v.text() {
                t if t == "null" && name != "sh" => String::new(),
                t => t,
            },
        });
    }
    Ok(out.join(sep).into())
}

pub fn base64_decode(s: &str) -> std::result::Result<Vec<u8>, usize> {
    let (mut out, mut bits, mut n) = (vec![], 0u32, 0);
    let bytes = to_bytes(s);
    for (i, c) in bytes.iter().enumerate() {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'\r' | b'\n' => continue,
            _ => return Err(i),
        };
        bits = bits << 6 | u32::from(six);
        n += 1;
        if n % 4 != 1 {
            out.push((bits >> (6 - 2 * ((n - 1) % 4))) as u8);
        }
    }
    if n % 4 == 1 {
        return Err(bytes.len() - 1);
    }
    Ok(out)
}

pub fn percent_decode(s: &str) -> std::result::Result<String, String> {
    let b = to_bytes(s);
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let code = b
            .get(i + 1..i + 3)
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        let Some(code) = code.and_then(|h| std::str::from_utf8(h).ok()) else {
            let bad = from_bytes(&b[i..b.len().min(i + 3)]);
            return Err(format!("invalid URL escape {}", quoted(&bad)));
        };
        out.push(u8::from_str_radix(code, 16).unwrap_or_default());
        i += 3;
    }
    Ok(from_bytes(&out))
}

pub fn math1(name: &str, x: f64) -> Option<f64> {
    Some(match name {
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "atan" => x.atan(),
        "sinh" => x.sinh(),
        "cosh" => x.cosh(),
        "tanh" => x.tanh(),
        "asinh" => x.asinh(),
        "acosh" => x.acosh(),
        "atanh" => x.atanh(),
        "floor" => x.floor(),
        "round" => x.round(),
        "nearbyint" | "rint" => x.round_ties_even(),
        "ceil" => x.ceil(),
        "trunc" => x.trunc(),
        "significand" => frexp(x).0 * 2.0,
        "fabs" => x.abs(),
        "sqrt" => x.sqrt(),
        "cbrt" => cbrt(x),
        "exp" => x.exp(),
        "exp10" => pow(10.0, x),
        "exp2" => x.exp2(),
        "expm1" => x.exp_m1(),
        "log" => libm::log(x),
        "log10" => libm::log(x) * std::f64::consts::LOG10_E,
        "log1p" => x.ln_1p(),
        "log2" => log2(x),
        "logb" if x == 0.0 => f64::NEG_INFINITY,
        "logb" if x.is_infinite() => f64::INFINITY,
        "logb" if x.is_nan() => x,
        "logb" => (frexp(x).1 - 1) as f64,
        "gamma" | "tgamma" => libm::tgamma(x),
        "lgamma" => libm::lgamma(x),
        "erf" => libm::erf(x),
        "erfc" => libm::erfc(x),
        "j0" => libm::j0(x),
        "j1" => libm::j1(x),
        "y0" => libm::y0(x),
        "y1" => libm::y1(x),
        _ => return None,
    })
}

pub fn math2(name: &str, x: f64, y: f64) -> Option<f64> {
    Some(match name {
        "atan2" => x.atan2(y),
        "copysign" => x.copysign(y),
        "drem" | "remainder" => {
            let r = libm::remainder(x, y);
            if r == 0.0 { r.copysign(x) } else { r }
        }
        "fdim" if x.is_nan() || y.is_nan() => f64::NAN,
        "fdim" if x <= y => 0.0,
        "fdim" => x - y,
        "fmax" => x.max(y),
        "fmin" => x.min(y),
        "fmod" => x % y,
        "hypot" => x.hypot(y),
        "nextafter" | "nexttoward" if x.is_nan() || y.is_nan() => f64::NAN,
        "nextafter" | "nexttoward" if x == y => x,
        "nextafter" | "nexttoward" if x < y => x.next_up(),
        "nextafter" | "nexttoward" => x.next_down(),
        "ldexp" | "scalb" | "scalbln" => scale(x, Float(y).int()?),
        "jn" => bessel_j(Float(x).int()?, y),
        "yn" => bessel_y(Float(x).int()?, y),
        "pow" => pow(x, y),
        _ => return None,
    })
}

fn log2(x: f64) -> f64 {
    let (fraction, exponent) = frexp(x);
    if fraction == 0.5 {
        return (exponent - 1) as f64;
    }
    libm::log(fraction) * std::f64::consts::LOG2_E + exponent as f64
}

/// Go's power, by repeated squaring, which can differ from the C library's in the last digit.
fn pow(x: f64, y: f64) -> f64 {
    let whole = y.abs().trunc();
    let part = y.abs() - whole;
    let special = x == 1.0 || x == 0.0 || !x.is_finite() || !y.is_finite();
    if special || y == 0.0 || (part != 0.0 && x < 0.0) || whole >= 9.2e18 {
        return x.powf(y);
    }
    if y.abs() == 0.5 {
        return if y > 0.0 { x.sqrt() } else { 1.0 / x.sqrt() };
    }
    if y == 1.0 {
        return x;
    }
    let (mut n, mut answer, mut exponent) = (whole as i64, 1.0, 0i64);
    if part > 0.5 {
        n += 1;
        answer = ((part - 1.0) * libm::log(x)).exp();
    } else if part != 0.0 {
        answer = (part * libm::log(x)).exp();
    }
    let (mut base, mut power) = frexp(x);
    while n != 0 {
        if power.abs() > 1 << 12 {
            exponent += power;
            break;
        }
        if n & 1 == 1 {
            answer *= base;
            exponent += power;
        }
        base *= base;
        power <<= 1;
        if base < 0.5 {
            base += base;
            power -= 1;
        }
        n >>= 1;
    }
    if y < 0.0 {
        (answer, exponent) = (1.0 / answer, -exponent);
    }
    scale(answer, exponent)
}

/// x * 2^n, in steps, so that a result in range is not lost to an intermediate one out of it.
fn scale(mut x: f64, n: i64) -> f64 {
    let mut n = n.clamp(-5000, 5000) as i32;
    while n != 0 {
        let step = n.clamp(-1000, 1000);
        x *= 2f64.powi(step);
        n -= step;
    }
    x
}

/// Go's cube root (FreeBSD's s_cbrt.c), which can differ from others in the last digit.
fn cbrt(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let size = x.abs();
    let mut t = f64::from_bits(size.to_bits() / 3 + (715_094_163 << 32));
    if size < f64::MIN_POSITIVE {
        t = (1u64 << 54) as f64 * size;
        t = f64::from_bits(t.to_bits() / 3 + (696_219_795 << 32));
    }
    // 23 bits by a rational approximation, then one step of Newton's method.
    let r = t * t / size;
    let s = 5.428_571_428_571_428e-1 + r * t;
    t *= 3.571_428_571_428_571_5e-1
        + 1.607_142_857_142_857_2 / (s + 1.414_285_714_285_714_4 + -7.053_061_224_489_796e-1 / s);
    t = f64::from_bits((t.to_bits() & (0xF_FFFF_FFFC << 28)) + (1 << 30));
    let r = size / (t * t);
    t += t * ((r - t) / (t + t + r));
    t.copysign(x)
}

/// Orders so large that the result is 0 are answered at once, as in gojq, not by a long recurrence.
fn bessel_j(n: i64, x: f64) -> f64 {
    use std::f64::consts::LN_2;
    let size = x.abs();
    let m = n.unsigned_abs() as f64;
    // |J_n(x)| <= (|x|/2)^|n| / |n|!
    if 0.0 < size
        && size.is_finite()
        && m * (size / 2.0).ln() - libm::lgamma(m + 1.0) < -1076.0 * LN_2
    {
        return if n & 1 != 0 && (n < 0) != (x < 0.0) {
            -0.0
        } else {
            0.0
        };
    }
    libm::jn(n.clamp(i32::MIN.into(), i32::MAX.into()) as i32, x)
}

/// The same for orders whose result is infinite.
fn bessel_y(n: i64, x: f64) -> f64 {
    use std::f64::consts::PI;
    let m = n.unsigned_abs() as f64;
    if 0.0 < x
        && x <= m - 1.0
        && (2.0 / (PI * x)).ln() + libm::lgamma(m) - (m - 1.0) * (x / 2.0).ln() > 710.0
    {
        return if n < 0 && n & 1 != 0 {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
    }
    libm::yn(n.clamp(i32::MIN.into(), i32::MAX.into()) as i32, x)
}

pub fn frexp(x: f64) -> (f64, i64) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let (x, extra) = if x.is_subnormal() {
        (x * 2f64.powi(54), -54)
    } else {
        (x, 0)
    };
    let bits = x.to_bits();
    let exponent = (bits >> 52 & 0x7FF) as i64 - 1022;
    let mantissa = f64::from_bits(bits & !(0x7FF << 52) | 1022 << 52);
    (mantissa, exponent + extra)
}

pub fn native(name: &'static str, v: &Val, a: &[Val]) -> Answer {
    let text = |v: &Val| -> std::result::Result<Rc<str>, Thrown> {
        match v {
            Str(s) => Ok(s.clone()),
            v => refuse(name, v),
        }
    };
    // Both the input and the argument must be strings.
    let two = || match (v, &a[0]) {
        (Str(s), Str(t)) => Ok((s.clone(), t.clone())),
        _ => refuse1(name, v, &a[0]),
    };
    Ok(match name {
        "builtins" => {
            let mut all: Vec<(String, usize)> = BUILTINS
                .lines()
                .filter_map(|l| l.strip_prefix("def "))
                .filter_map(|l| {
                    let end = l.find([':', '('])?;
                    let params = l[end..].strip_prefix('(');
                    let n = params.map_or(0, |p| {
                        p.split(')').next().map_or(0, |p| p.split(';').count())
                    });
                    Some((l[..end].to_string(), n))
                })
                .chain(NATIVES.split_whitespace().filter_map(|n| {
                    let (name, n) = n.split_at(n.len() - 1);
                    Some((name.to_string(), n.parse().ok()?))
                }))
                .filter(|(n, _)| !n.starts_with('_'))
                .collect();
            all.sort();
            arr(all
                .into_iter()
                .map(|(n, a)| format!("{n}/{a}").into())
                .collect())
        }
        "modulemeta" => return throw(format!("cannot load module: {}", quoted(&text(v)?))),
        "length" => match v {
            Null => Int(0),
            Str(s) => int(s.chars().count()),
            Arr(items) => int(items.len()),
            Obj(m) => int(m.len()),
            Lit(s) => Lit(s.strip_prefix('-').unwrap_or(s).into()),
            v => match v.num() {
                Some(Num::F(f)) => Float(f.abs()),
                Some(n) if n.float() < 0.0 => whole(n.big().negated()),
                Some(_) => v.clone(),
                None => return refuse(name, v),
            },
        },
        "utf8bytelength" => int(to_bytes(&text(v)?).len()),
        "keys" => match v {
            Arr(items) => arr((0..items.len()).map(int).collect()),
            Obj(m) => arr(m.keys().cloned().map(Str).collect()),
            v => return refuse(name, v),
        },
        "has" => match (v, &a[0]) {
            (Null, _) => Bool(false),
            (Obj(m), Str(k)) => Bool(m.contains_key(k)),
            (Arr(items), k) if k.num().is_some() => {
                Bool((0..items.len() as i64).contains(&k.int().unwrap_or(-1)))
            }
            (v, k) => return refuse1(name, v, k),
        },
        "add" => match values_of(v) {
            Some(items) => sum(items.into_iter())?,
            None => return refuse(name, v),
        },
        "toboolean" => match v {
            Bool(b) => Bool(*b),
            Str(s) if &**s == "true" => Bool(true),
            Str(s) if &**s == "false" => Bool(false),
            Str(_) => return failed(name, v, "invalid boolean"),
            v => return refuse(name, v),
        },
        "tonumber" => match v {
            Str(s) if valid_number(s) => parse_number(s),
            Str(_) => return failed(name, v, "invalid number"),
            v if v.num().is_some() => v.clone(),
            v => return refuse(name, v),
        },
        "tostring" => Str(v.string()),
        "type" => v.kind().into(),
        "reverse" => match v {
            Arr(items) => arr(items.iter().rev().cloned().collect()),
            v => return refuse(name, v),
        },
        "contains" => Bool(contains(v, &a[0])?),
        "inside" => Bool(contains(&a[0], v)?),
        "indices" | "index" | "rindex" => {
            let points = |s: &str| s.chars().map(|c| Int(c as i64)).collect::<Vec<_>>();
            let (items, xs) = match (v, &a[0]) {
                (Null, _) => return Ok(Null),
                (Arr(items), Arr(xs)) => (items.to_vec(), xs.to_vec()),
                (Arr(items), x) => (items.to_vec(), vec![x.clone()]),
                (Str(s), Str(x)) => (points(s), points(x)),
                (v, x) => return refuse1(name, v, x),
            };
            match name {
                "indices" => positions(&items, &xs),
                "index" => find_from(&items, &xs).next().map_or(Null, int),
                _ => find_from(&items, &xs).next_back().map_or(Null, int),
            }
        }
        "startswith" => two().map(|(s, t)| Bool(s.starts_with(&*t)))?,
        "endswith" => two().map(|(s, t)| Bool(s.ends_with(&*t)))?,
        "ltrimstr" => two().map(|(s, t)| s.strip_prefix(&*t).unwrap_or(&s).into())?,
        "rtrimstr" => two().map(|(s, t)| s.strip_suffix(&*t).unwrap_or(&s).into())?,
        "trimstr" => two().map(|(s, t)| {
            let s = s.strip_prefix(&*t).unwrap_or(&s);
            s.strip_suffix(&*t).unwrap_or(s).into()
        })?,
        "ltrim" => text(v)?.trim_start().into(),
        "rtrim" => text(v)?.trim_end().into(),
        "trim" => text(v)?.trim().into(),
        "explode" => arr(text(v)?
            .chars()
            .map(|c| Int(raw_byte(c).map_or(c as i64, |_| 0xFFFD)))
            .collect()),
        "implode" => match v {
            Arr(items) => {
                let mut out = String::new();
                for i in items.iter() {
                    let Some(n) = i.int() else {
                        return refuse(name, v);
                    };
                    let c = u32::try_from(n).ok().and_then(char::from_u32);
                    out.push(c.unwrap_or('\u{FFFD}'));
                }
                out.into()
            }
            v => return refuse(name, v),
        },
        "split" => two().map(|(s, t)| split(&s, &t))?,
        "join" => {
            let Some(items) = values_of(v) else {
                return refuse1(name, v, &a[0]);
            };
            if items.is_empty() {
                return Ok("".into());
            }
            let parts = items.into_iter().enumerate().flat_map(|(i, v)| {
                let sep = if i == 0 { "".into() } else { a[0].clone() };
                let v = match v {
                    Bool(_) | Int(_) | Long(_) | Float(_) | Lit(_) => v.text().into(),
                    v => v,
                };
                [sep, v]
            });
            sum(parts)?
        }
        "ascii_downcase" => text(v)?.to_ascii_lowercase().into(),
        "ascii_upcase" => text(v)?.to_ascii_uppercase().into(),
        "tojson" => v.text().into(),
        "fromjson" => {
            let s = text(v)?;
            let mut r = Reader::new(s.as_bytes());
            let read = if r.peek().is_none() {
                Err("EOF".to_string())
            } else {
                r.value(0)
            };
            match read {
                Ok(_) if r.peek().is_some() => return refuse(name, v),
                Ok(j) => j.literal().or_else(throw)?,
                Err(e) if e == END => return failed(name, v, "unexpected EOF"),
                Err(e) => return failed(name, v, &e),
            }
        }
        "format" => {
            let format = format!("@{}", text(&a[0])?);
            match format_function(&format) {
                Some(f) => return native(f, v, &[]),
                None => return throw(format!("format not defined: {format}")),
            }
        }
        "_tohtml" => {
            let mut out = String::new();
            for c in v.string().chars() {
                match c {
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '&' => out.push_str("&amp;"),
                    '\'' => out.push_str("&apos;"),
                    '"' => out.push_str("&quot;"),
                    c => out.push(c),
                }
            }
            out.into()
        }
        "_touri" => {
            let mut out = String::new();
            for b in to_bytes(&v.string()) {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            out.into()
        }
        "_tourid" => match percent_decode(&v.string()) {
            Ok(s) => s.into(),
            Err(e) => return failed("@urid", v, &e),
        },
        "_tocsv" => row("csv", v, ",", |s| {
            format!("\"{}\"", s.replace('"', "\"\"").replace('\0', "\\0"))
        })?,
        "_totsv" => row("tsv", v, "\t", |s| {
            s.replace('\\', "\\\\")
                .replace('\t', "\\t")
                .replace('\r', "\\r")
                .replace('\n', "\\n")
                .replace('\0', "\\0")
        })?,
        "_tosh" => {
            let all = match v {
                Arr(_) => v.clone(),
                v => arr(vec![v.clone()]),
            };
            row("sh", &all, " ", |s| {
                format!("'{}'", s.replace('\'', r"'\''").replace('\0', "\\0"))
            })?
        }
        "_tobase64" => STANDARD.encode(to_bytes(&v.string())).into(),
        "_tobase64d" => {
            let s = v.string();
            match base64_decode(s.split('=').next().unwrap_or_default()) {
                Ok(b) => from_bytes(&b).into(),
                Err(at) => {
                    let why = format!("illegal base64 data at input byte {at}");
                    return failed("@base64d", v, &why);
                }
            }
        }
        "_plus" if v.num().is_some() => v.clone(),
        "_plus" => return throw(format!("cannot plus: {}", v.typed())),
        "_negate" => match negate(v) {
            Some(v) => v,
            None => return throw(format!("cannot negate: {}", v.typed())),
        },
        "_add" => add(&a[0], &a[1])?,
        "_subtract" => match (&a[0], &a[1]) {
            (Arr(l), Arr(r)) => arr(l
                .iter()
                .filter(|l| !r.iter().any(|r| same(l, r)))
                .cloned()
                .collect()),
            (l, r) => match (l.num(), r.num()) {
                (Some(l), Some(r)) => arith(&l, &r, i64::checked_sub, Big::sub, |l, r| l - r),
                _ => return mismatch("subtract", l, r),
            },
        },
        "_multiply" => match (&a[0], &a[1]) {
            (Obj(l), Obj(r)) => merge(l, r),
            (Str(s), n) | (n, Str(s)) if n.num().is_some() => {
                repeat(s, n.float().unwrap_or_default())?
            }
            (l, r) => match (l.num(), r.num()) {
                (Some(l), Some(r)) => arith(&l, &r, i64::checked_mul, Big::mul, |l, r| l * r),
                _ => return mismatch("multiply", l, r),
            },
        },
        "_divide" => match (&a[0], &a[1]) {
            (Str(l), Str(r)) => split(l, r),
            (l, r) => match (l.num(), r.num()) {
                (Some(_), Some(n)) if n.float() == 0.0 => {
                    return throw(format!("cannot divide {} by: {}", l.typed(), r.typed()));
                }
                (Some(l), Some(r)) => {
                    if !matches!((&l, &r), (Num::F(_), _) | (_, Num::F(_))) {
                        let (whole_part, rest) = l.big().div_rem(&r.big());
                        if rest.is_zero() {
                            return Ok(whole(whole_part));
                        }
                    }
                    Float(l.float() / r.float())
                }
                _ => return mismatch("divide", l, r),
            },
        },
        "_modulo" => match (a[0].num(), a[1].num()) {
            (Some(l), Some(r)) => {
                if l.float().is_nan() || r.float().is_nan() {
                    return Ok(Float(f64::NAN));
                }
                // With a float, both are truncated to 64 bits first.
                let floats = matches!((&l, &r), (Num::F(_), _) | (_, Num::F(_)));
                let near = |n: &Num| match n {
                    n if floats => Big::from(n.float() as i64),
                    n => n.big(),
                };
                let (l, r) = (near(&l), near(&r));
                if r.is_zero() {
                    return throw(format!(
                        "cannot modulo {} by: {}",
                        a[0].typed(),
                        a[1].typed()
                    ));
                }
                whole(l.div_rem(&r).1)
            }
            _ => return mismatch("modulo", &a[0], &a[1]),
        },
        "_alternative" => a[usize::from(!a[0].truthy())].clone(),
        "_equal" => Bool(same(&a[0], &a[1])),
        "_notequal" => Bool(!same(&a[0], &a[1])),
        "_greater" => Bool(compare(&a[0], &a[1]).is_gt()),
        "_less" => Bool(compare(&a[0], &a[1]).is_lt()),
        "_greatereq" => Bool(compare(&a[0], &a[1]).is_ge()),
        "_lesseq" => Bool(compare(&a[0], &a[1]).is_le()),
        "flatten" => {
            let Some(items) = values_of(v) else {
                return refuse(name, v);
            };
            let depth = match a.first() {
                None => -1.0,
                Some(d) => match d.float() {
                    None => return refuse(name, d),
                    Some(n) if less(n, 0.0) => {
                        return throw(format!(
                            "flatten depth should not be negative: {}",
                            Float(n).preview()
                        ));
                    }
                    Some(n) => n,
                },
            };
            let mut out = vec![];
            flatten(&mut out, &items, depth);
            arr(out)
        }
        "min" | "max" => match v {
            Arr(items) => extreme(items, items, name == "min"),
            v => return refuse(name, v),
        },
        "_min_by" | "_max_by" => {
            let keys = keys_for(&name[1..], v, &a[0])?;
            extreme(&values_of(v).unwrap_or_default(), &keys, name == "_min_by")
        }
        "sort" | "_sort_by" => {
            let x = a.first().unwrap_or(v);
            let all = sorted(name.trim_start_matches('_'), v, x)?;
            arr(all.into_iter().map(|(_, v)| v).collect())
        }
        "_group_by" | "unique" | "_unique_by" => {
            let x = a.first().unwrap_or(v);
            let mut groups: Vec<(Val, Vec<Val>)> = vec![];
            for (k, v) in sorted(name.trim_start_matches('_'), v, x)? {
                match groups.last_mut() {
                    Some((last, own)) if same(last, &k) => own.push(v),
                    _ => groups.push((k, vec![v])),
                }
            }
            let group = name == "_group_by";
            arr(groups
                .into_iter()
                .map(|(_, mut own)| if group { arr(own) } else { own.swap_remove(0) })
                .collect())
        }
        "frexp" | "modf" => {
            let Some(x) = v.float() else {
                return refuse(name, v);
            };
            if name == "frexp" {
                let (f, e) = frexp(x);
                arr(vec![Float(f), Int(e)])
            } else if x.is_infinite() {
                arr(vec![Float(0f64.copysign(x)), Float(x)])
            } else {
                arr(vec![Float((x - x.trunc()).copysign(x)), Float(x.trunc())])
            }
        }
        "fma" => {
            let mut n = [0.0; 3];
            for (n, a) in n.iter_mut().zip(a) {
                match a.float() {
                    Some(f) => *n = f,
                    None => return refuse(name, a),
                }
            }
            Float(n[0].mul_add(n[1], n[2]))
        }
        "infinite" => Float(f64::INFINITY),
        "nan" => Float(f64::NAN),
        "isfinite" => Bool(v.float().is_some_and(|f| !f.is_infinite())),
        "isinfinite" => Bool(v.float().is_some_and(f64::is_infinite)),
        "isnan" => Bool(v.float().is_some_and(f64::is_nan)),
        "isnormal" => Bool(v.float().is_some_and(f64::is_normal)),
        "setpath" => setpath(v.clone(), &a[0], a[1].clone())?,
        "delpaths" => delpaths(v.clone(), &a[0])?,
        "transpose" => {
            let Arr(rows) = v else {
                return refuse(name, v);
            };
            let mut out: Vec<Vec<Val>> = vec![];
            for (i, r) in rows.iter().enumerate() {
                let Arr(r) = r else {
                    return refuse(name, v);
                };
                if out.len() < r.len() {
                    out.resize(r.len(), vec![Null; rows.len()]);
                }
                for (j, v) in r.iter().enumerate() {
                    out[j][i] = v.clone();
                }
            }
            arr(out.into_iter().map(arr).collect())
        }
        "bsearch" => match v {
            Arr(items) => {
                let at = items.partition_point(|v| compare(v, &a[0]).is_lt());
                if items.get(at).is_some_and(|v| same(v, &a[0])) {
                    int(at)
                } else {
                    Int(-(at as i64) - 1)
                }
            }
            v => return refuse1(name, v, &a[0]),
        },
        "gmtime" | "localtime" | "mktime" | "strftime" | "strflocaltime" | "strptime" | "now" => {
            return dates::call(name, v, a);
        }
        "_captures" => {
            let Arr(items) = v else {
                return throw(format!("expected an array but got: {}", v.typed()));
            };
            let mut m = BTreeMap::new();
            for c in items.iter() {
                if let Obj(c) = c
                    && let Some(Str(name)) = c.get("name")
                {
                    m.insert(name.clone(), c.get("string").cloned().unwrap_or_default());
                }
            }
            Obj(Rc::new(m))
        }
        "error" => return Err(Thrown::Value(a.first().unwrap_or(v).clone())),
        name if a.is_empty() => match v.float() {
            Some(x) => Float(math1(name, x).unwrap_or(f64::NAN)),
            None => return refuse(name, v),
        },
        name => {
            let (Some(x), Some(y)) = (a[0].float(), a[1].float()) else {
                let bad = usize::from(a[0].num().is_some());
                return refuse(name, &a[bad]);
            };
            Float(math2(name, x, y).unwrap_or(f64::NAN))
        }
    })
}

impl Machine {
    /// match and test: the pattern, the flags, and whether only to test.
    pub fn matches(&self, v: &Val, a: &[Val]) -> Answer {
        let testing = matches!(a[2], Bool(true));
        let (s, re, flags) = match (v, &a[0], &a[1]) {
            (Str(s), Str(re), Str(flags)) => (s, re, &**flags),
            (Str(s), Str(re), Null) => (s, re, ""),
            _ => {
                let name = if testing { "test" } else { "match" };
                let call = format!("{name}({}; {})", a[0].preview(), a[1].preview());
                return refuse(&call, v);
            }
        };
        if flags.contains(|c| !matches!(c, 'g' | 'i' | 'm')) {
            let flags = quoted(flags);
            return throw(format!("unsupported regular expression flag: {flags}"));
        }
        let mut full = re.to_string();
        if flags.contains('i') {
            full.insert_str(0, "(?i)");
        }
        if flags.contains('m') {
            full.insert_str(0, "(?s)");
        }
        let known = self.regexes.borrow().get(&full).cloned();
        let re = match known {
            Some(re) => re,
            None => {
                let re = regex::Regex::new(&full).or_else(|e| {
                    let full = quoted(&full);
                    throw(format!("invalid regular expression {full}: {e}"))
                })?;
                let re = Rc::new(re);
                self.regexes.borrow_mut().insert(full, re.clone());
                re
            }
        };
        let chars: Vec<char> = s.chars().collect();
        if testing {
            return Ok(Bool(re.find(&chars, 0).is_some()));
        }
        let mut out = vec![];
        for m in re.find_all(&chars, !flags.contains('g')) {
            let part = |a: usize, b: usize| Val::from(chars[a..b].iter().collect::<String>());
            let captures = m[1..].iter().zip(&re.names).map(|(span, name)| {
                let name = name.as_deref().map_or(Null, Val::from);
                match span {
                    Some((a, b)) => obj([
                        ("name", name),
                        ("offset", int(*a)),
                        ("length", int(b - a)),
                        ("string", part(*a, *b)),
                    ]),
                    None => obj([
                        ("name", name),
                        ("offset", Int(-1)),
                        ("length", Int(0)),
                        ("string", Null),
                    ]),
                }
            });
            let (a, b) = m[0].unwrap_or_default();
            out.push(obj([
                ("offset", int(a)),
                ("length", int(b - a)),
                ("string", part(a, b)),
                ("captures", arr(captures.collect())),
            ]));
        }
        Ok(arr(out))
    }
}
