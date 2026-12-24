//! Runs a query by callbacks: `out` is called once for each result, which gives the order of
//! gojq's backtracking.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use crate::fault::Fault;

use super::builtins::{add, delpaths, getpath, index, native, setpath, slice};
use super::compile::*;
use super::regex;
use super::value::Val::{self, Arr, Bool, Float, Int, Lit, Null, Obj, Str};
use super::value::{Thrown, arr, compare, int, obj, refuse, throw};

/// Why a run stopped.
pub enum Stop {
    Error(Thrown),
    /// An error of what consumes a try's results, which that try must not catch.
    Beyond(Box<Stop>),
    Break(u64),
    /// halt, or halt_error with its value.
    Halt(Option<Val>),
    /// The output is gone.
    Output(Fault),
}

impl From<Thrown> for Stop {
    fn from(t: Thrown) -> Stop {
        Stop::Error(t)
    }
}

pub type Run = std::result::Result<(), Stop>;

/// Where a value was found, for path(f): its key, what it was found in and the value there.
pub struct Place {
    pub key: Option<Val>,
    pub up: Option<Rc<Place>>,
    pub value: Val,
}

/// A value on its way through a query. `at` is set inside path(f).
#[derive(Clone)]
pub struct Item {
    pub v: Val,
    pub at: Option<Rc<Place>>,
}

impl Item {
    pub fn plain(v: Val) -> Item {
        Item { v, at: None }
    }

    /// Another value; the place stays the one of the last value that had one, as in gojq.
    pub fn with(&self, v: Val) -> Item {
        Item {
            v,
            at: self.at.clone(),
        }
    }

    pub fn child(&self, key: Val, v: Val) -> Item {
        let at = self.at.as_ref().map(|up| {
            Rc::new(Place {
                key: Some(key),
                up: Some(up.clone()),
                value: v.clone(),
            })
        });
        Item { v, at }
    }

    /// Whether the value is still the one at its place, so a path to it exists.
    pub fn intact(&self) -> bool {
        let Some(at) = &self.at else { return true };
        match (&self.v, &at.value) {
            (Arr(a), Arr(b)) => Rc::ptr_eq(a, b) || (a.is_empty() && b.is_empty()),
            (Obj(a), Obj(b)) => Rc::ptr_eq(a, b),
            (Float(a), Float(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Int(a), Int(b)) => a == b,
            (Str(a), Str(b)) => a == b,
            (Bool(a), Bool(b)) => a == b,
            (Lit(a), Lit(b)) => a == b,
            (Null, Null) => true,
            _ => false,
        }
    }

    /// .[k]
    fn get(&self, k: Val) -> std::result::Result<Item, Stop> {
        let v = index(&self.v, &k)?;
        self.check()?;
        Ok(self.child(k, v))
    }

    /// .[start:end]
    fn part(&self, end: Val, start: Val) -> std::result::Result<Item, Stop> {
        let v = slice(&self.v, &end, &start)?;
        self.check()?;
        Ok(self.child(obj([("start", start), ("end", end)]), v))
    }

    pub fn check(&self) -> Run {
        if self.intact() {
            return Ok(());
        }
        Ok(throw(format!("invalid path against: {}", self.v.typed()))?)
    }
}

#[derive(Clone)]
pub enum Bound {
    Var(Val),
    Label(u64),
    Function(Rc<Function>),
    Arg(Code, Env),
}

pub struct Frame {
    pub bound: Bound,
    pub up: Env,
}

/// The bindings in reach, the newest first.
pub type Env = Option<Rc<Frame>>;

pub fn bind(up: &Env, bound: Bound) -> Env {
    Some(Rc::new(Frame {
        bound,
        up: up.clone(),
    }))
}

pub fn look(env: &Env, depth: usize) -> &Env {
    let mut at = env;
    for _ in 0..depth {
        match at {
            Some(f) => at = &f.up,
            None => break,
        }
    }
    at
}

/// What the binding at `depth` holds.
pub fn found(env: &Env, depth: usize) -> Option<&Bound> {
    look(env, depth).as_ref().map(|f| &f.bound)
}

impl Ir {
    /// The binding an Arg names; past the end for other code.
    fn arg(&self) -> usize {
        match self {
            Ir::Arg(at) => *at,
            _ => usize::MAX,
        }
    }
}

pub type Out<'a> = &'a mut dyn FnMut(Item) -> Run;

pub struct Machine {
    pub functions: Vec<Rc<Function>>,
    pub labels: Cell<u64>,
    /// The lowest address the stack may reach.
    pub floor: usize,
    pub regexes: RefCell<HashMap<String, Rc<regex::Regex>>>,
}

impl Machine {
    /// Runs `code`, calling `out` for each result. What comes last in it runs in the same loop, so a
    /// function that ends by calling itself does not use up the stack.
    pub fn eval(&self, code: &Code, env: &Env, mut it: Item, out: Out) -> Run {
        let (mut code, mut env) = (code.clone(), env.clone());
        loop {
            let marker = 0u8;
            if (&raw const marker as usize) < self.floor {
                return Ok(throw("the query recurses too deeply")?);
            }
            let own = code;
            match &own.ir {
                Ir::Id => return out(it),
                Ir::Pipe(l, r) => {
                    let Some(x) = self.single(l, &env, &it)? else {
                        return self.eval(l, &env, it, &mut |x| self.eval(r, &env, x, out));
                    };
                    it = x;
                    code = r.clone();
                }
                Ir::Comma(l, r) => {
                    self.eval(l, &env, it.clone(), out)?;
                    code = r.clone();
                }
                Ir::Alt(l, r) => {
                    if self.alternative(l, &env, &it, out)? {
                        return Ok(());
                    }
                    code = r.clone();
                }
                Ir::If(test, then, other) => {
                    let input = Item::plain(it.v.clone());
                    let Some(x) = self.single(test, &env, &input)? else {
                        return self.eval(
                            test,
                            &env,
                            input,
                            &mut |x| match (x.v.truthy(), other) {
                                (true, _) => self.eval(then, &env, it.clone(), out),
                                (false, Some(other)) => self.eval(other, &env, it.clone(), out),
                                (false, None) => out(it.clone()),
                            },
                        );
                    };
                    code = match (x.v.truthy(), other) {
                        (true, _) => then.clone(),
                        (false, Some(other)) => other.clone(),
                        (false, None) => return out(it),
                    };
                }
                Ir::Def(f, rest) => {
                    env = bind(&env, Bound::Function(f.clone()));
                    code = rest.clone();
                }
                Ir::Arg(at) => {
                    let Some(Bound::Arg(own, up)) = found(&env, *at) else {
                        return broken();
                    };
                    (code, env) = (own.clone(), up.clone());
                }
                Ir::Bind(l, b) => {
                    let input = Item::plain(it.v.clone());
                    let simple = match &b.ways[..] {
                        [way] if matches!(way.pattern, Shape::Var) => {
                            self.single(l, &env, &input)?.map(|x| (x, way))
                        }
                        _ => None,
                    };
                    let Some((x, way)) = simple else {
                        return self.eval(l, &env, input, &mut |x| {
                            self.patterns(b, &x.v, &env, &mut |env, way| {
                                self.eval(&way.body, env, it.clone(), out)
                            })
                        });
                    };
                    env = bind(&env, Bound::Var(x.v));
                    code = way.body.clone();
                }
                Ir::Call(at, args) => {
                    let up = look(&env, *at).clone();
                    let Some(Bound::Function(f)) = found(&env, *at) else {
                        return broken();
                    };
                    let f = f.clone();
                    let Some(next) = self.call(&f, up, args, &env, &it, out)? else {
                        return Ok(());
                    };
                    (code, env) = next;
                }
                Ir::Builtin(at, args) => {
                    let f = &self.functions[*at];
                    let Some(next) = self.call(f, None, args, &env, &it, out)? else {
                        return Ok(());
                    };
                    (code, env) = next;
                }
                _ if own.one => return out(self.one(&own, &env, it)?),
                _ => return self.branch(&own, &env, it, out),
            }
        }
    }

    /// The result of code that has exactly one, or None when it may have more or fewer.
    pub fn single(
        &self,
        code: &Code,
        env: &Env,
        it: &Item,
    ) -> std::result::Result<Option<Item>, Stop> {
        if code.one {
            return self.one(code, env, it.clone()).map(Some);
        }
        match (&code.ir, found(env, code.ir.arg())) {
            (Ir::Arg(_), Some(Bound::Arg(own, up))) => self.single(own, up, it),
            _ => Ok(None),
        }
    }

    /// Runs code whose `one` is set.
    pub fn one(&self, code: &Code, env: &Env, it: Item) -> std::result::Result<Item, Stop> {
        let marker = 0u8;
        if (&raw const marker as usize) < self.floor {
            return Ok(throw("the query recurses too deeply")?);
        }
        let plain = |code: &Code| self.one(code, env, Item::plain(it.v.clone()));
        Ok(match &code.ir {
            Ir::Id => it,
            Ir::Const(v) => it.with(v.clone()),
            Ir::Var(at) => match found(env, *at) {
                Some(Bound::Var(v)) => it.with(v.clone()),
                _ => return Ok(throw(BROKEN)?),
            },
            Ir::Get(k) => {
                let v = index(&it.v, k)?;
                it.check()?;
                it.child(k.clone(), v)
            }
            Ir::Pipe(l, r) => {
                let x = self.one(l, env, it)?;
                self.one(r, env, x)?
            }
            Ir::And(l, r) => {
                let yes = plain(l)?.v.truthy() && plain(r)?.v.truthy();
                it.with(Bool(yes))
            }
            Ir::Or(l, r) => {
                let yes = plain(l)?.v.truthy() || plain(r)?.v.truthy();
                it.with(Bool(yes))
            }
            Ir::If(test, then, other) => match (plain(test)?.v.truthy(), other) {
                (true, _) => self.one(then, env, it)?,
                (false, Some(other)) => self.one(other, env, it)?,
                (false, None) => it,
            },
            Ir::Def(f, rest) => self.one(rest, &bind(env, Bound::Function(f.clone())), it)?,
            Ir::Index(l, k) => {
                let k = plain(k)?.v;
                self.one(l, env, it)?.get(k)?
            }
            Ir::Slice(l, end, start) => {
                let (start, end) = (plain(start)?.v, plain(end)?.v);
                self.one(l, env, it)?.part(end, start)?
            }
            Ir::Native(name, args) => {
                let mut values = vec![Null; args.len()];
                for (v, a) in values.iter_mut().zip(args).rev() {
                    *v = plain(a)?.v;
                }
                self.apply(name, &it, &values)?
            }
            Ir::Object(entries) => {
                let mut done = vec![];
                for (key, value) in entries {
                    let key = plain(key)?.v;
                    let value = match value {
                        Some(q) => plain(q)?.v,
                        None => index(&it.v, &key)?,
                    };
                    done.push((key, value));
                }
                it.with(object(&done)?)
            }
            Ir::Array(q) => {
                let mut items = vec![];
                self.eval(q, env, Item::plain(it.v.clone()), &mut |x| {
                    items.push(x.v);
                    Ok(())
                })?;
                it.with(arr(items))
            }
            Ir::Assign(p, x) => {
                let x = plain(x)?.v;
                it.with(self.assign(p, env, &it.v, &x)?)
            }
            Ir::Modify(p, f) => {
                let mut v = it.v.clone();
                let mut gone = vec![];
                self.paths(p, env, &it.v, &mut |path| {
                    let path = arr(path);
                    let old = getpath(&v, &path)?;
                    match self.first(f, env, old)? {
                        Some(new) => v = setpath(std::mem::take(&mut v), &path, new)?,
                        None => gone.push(path),
                    }
                    Ok(())
                })?;
                it.with(delpaths(v, &arr(gone))?)
            }
            _ => return Ok(throw(BROKEN)?),
        })
    }

    pub fn assign(
        &self,
        p: &Code,
        env: &Env,
        input: &Val,
        x: &Val,
    ) -> std::result::Result<Val, Stop> {
        let mut v = input.clone();
        self.paths(p, env, input, &mut |path| {
            v = setpath(std::mem::take(&mut v), &arr(path), x.clone())?;
            Ok(())
        })?;
        Ok(v)
    }

    /// The left side of //: its results that are neither false nor null. Says if there was one.
    pub fn alternative(
        &self,
        l: &Code,
        env: &Env,
        it: &Item,
        out: Out,
    ) -> std::result::Result<bool, Stop> {
        let mut found = false;
        self.eval(l, env, it.clone(), &mut |x| {
            if !x.v.truthy() {
                return Ok(());
            }
            found = true;
            out(x)
        })?;
        Ok(found)
    }

    /// Runs code that may have any number of results and does not end in other code.
    pub fn branch(&self, code: &Code, env: &Env, it: Item, out: Out) -> Run {
        let input = Item::plain(it.v.clone());
        match &code.ir {
            Ir::And(l, r) | Ir::Or(l, r) => {
                let and = matches!(code.ir, Ir::And(..));
                self.eval(l, env, input.clone(), &mut |x| {
                    if x.v.truthy() != and {
                        return out(it.with(Bool(!and)));
                    }
                    self.eval(r, env, input.clone(), &mut |x| {
                        out(it.with(Bool(x.v.truthy())))
                    })
                })
            }
            Ir::Try(body, catch) => {
                let result = self.eval(body, env, it.clone(), &mut |x| {
                    out(x).map_err(|e| match e {
                        Stop::Error(_) | Stop::Beyond(_) => Stop::Beyond(Box::new(e)),
                        e => e,
                    })
                });
                match (result, catch) {
                    (Err(Stop::Beyond(e)), _) => Err(*e),
                    (Err(Stop::Error(e)), Some(catch)) => {
                        let v = match e {
                            Thrown::Msg(m) => m.into(),
                            Thrown::Value(v) => v,
                        };
                        self.eval(catch, env, it.with(v), out)
                    }
                    (Err(Stop::Error(_)), None) => Ok(()),
                    (r, _) => r,
                }
            }
            Ir::Reduce(source, start, b) => self.eval(start, env, it.clone(), &mut |s| {
                let mut state = s.v;
                self.eval(source, env, it.clone(), &mut |x| {
                    self.patterns(b, &x.v, env, &mut |env, way| {
                        let input = x.with(state.clone());
                        self.eval(&way.body, env, input, &mut |y| {
                            state = y.v;
                            Ok(())
                        })
                    })
                })?;
                out(it.with(std::mem::take(&mut state)))
            }),
            Ir::Foreach(source, start, b) => self.eval(start, env, it.clone(), &mut |s| {
                let mut state = s.v;
                self.eval(source, env, it.clone(), &mut |x| {
                    self.patterns(b, &x.v, env, &mut |env, way| {
                        let input = x.with(state.clone());
                        self.eval(&way.body, env, input, &mut |y| {
                            state = y.v.clone();
                            match &way.extract {
                                Some(e) => self.eval(e, env, y, out),
                                None => out(y),
                            }
                        })
                    })
                })
            }),
            Ir::Label(body) => {
                let label = self.labels.get();
                self.labels.set(label + 1);
                match self.eval(body, &bind(env, Bound::Label(label)), it, out) {
                    Err(Stop::Break(l)) if l == label => Ok(()),
                    r => r,
                }
            }
            Ir::Break(at) => match found(env, *at) {
                Some(Bound::Label(l)) => Err(Stop::Break(*l)),
                _ => broken(),
            },
            Ir::Object(entries) => self.object(entries, env, &it, &mut vec![], out),
            Ir::Iter => {
                if matches!(it.v, Arr(_) | Obj(_)) && !it.intact() {
                    let why = format!("invalid path on iterating against: {}", it.v.typed());
                    return Ok(throw(why)?);
                }
                match &it.v {
                    Arr(items) => items
                        .iter()
                        .enumerate()
                        .try_for_each(|(i, v)| out(it.child(int(i), v.clone()))),
                    Obj(m) => m
                        .iter()
                        .try_for_each(|(k, v)| out(it.child(Str(k.clone()), v.clone()))),
                    v => Ok(throw(format!("cannot iterate over: {}", v.typed()))?),
                }
            }
            Ir::Index(l, k) => self.eval(k, env, input, &mut |k| {
                self.eval(l, env, it.clone(), &mut |x| out(x.get(k.v.clone())?))
            }),
            Ir::Slice(l, end, start) => self.eval(start, env, input.clone(), &mut |s| {
                self.eval(end, env, input.clone(), &mut |e| {
                    self.eval(l, env, it.clone(), &mut |x| {
                        out(x.part(e.v.clone(), s.v.clone())?)
                    })
                })
            }),
            Ir::Native(name, args) => {
                let mut values = vec![Null; args.len()];
                self.native(name, args, args.len(), &mut values, env, &it, out)
            }
            Ir::Range(args) => self.eval(&args[2], env, input.clone(), &mut |step| {
                self.eval(&args[1], env, input.clone(), &mut |end| {
                    self.eval(&args[0], env, input.clone(), &mut |start| {
                        for v in [&start.v, &end.v, &step.v] {
                            if v.num().is_none() {
                                refuse("range", v)?;
                            }
                        }
                        let up = compare(&step.v, &Int(0));
                        let mut v = start.v;
                        // Runs while the step points from the value to the end.
                        while up.is_ne() && compare(&v, &end.v) == up.reverse() {
                            out(it.with(v.clone()))?;
                            v = add(&v, &step.v)?;
                        }
                        Ok(())
                    })
                })
            }),
            Ir::Path(f) => self.paths(f, env, &it.v, &mut |path| out(it.with(arr(path)))),
            Ir::GetPath(p) => self.eval(p, env, input, &mut |p| {
                let v = getpath(&it.v, &p.v)?;
                it.check()?;
                let mut found = it.with(v.clone());
                if let Arr(path) = &p.v {
                    for k in path.iter() {
                        found = found.child(k.clone(), v.clone());
                    }
                }
                out(found)
            }),
            Ir::Last(g) => {
                let mut last = None;
                self.eval(g, env, it, &mut |x| {
                    last = Some(x);
                    Ok(())
                })?;
                last.map_or(Ok(()), out)
            }
            Ir::Assign(p, x) => self.eval(x, env, input, &mut |x| {
                out(it.with(self.assign(p, env, &it.v, &x.v)?))
            }),
            _ => broken(),
        }
    }

    /// Binds a function's arguments and gives its body to run, or runs it itself when an argument
    /// for a $ parameter may have several results.
    pub fn call(
        &self,
        f: &Function,
        mut own: Env,
        args: &[Code],
        env: &Env,
        it: &Item,
        out: Out,
    ) -> std::result::Result<Option<(Code, Env)>, Stop> {
        for a in args {
            // An argument that only names one of the caller's is that one, so that recursion does
            // not build a chain.
            let bound = match (&a.ir, found(env, a.ir.arg())) {
                (Ir::Arg(_), Some(b)) => b.clone(),
                _ => Bound::Arg(a.clone(), env.clone()),
            };
            own = bind(&own, bound);
        }
        let Some(body) = f.body.get() else {
            return Ok(throw(BROKEN)?);
        };
        let mut values: Vec<usize> = vec![];
        for (i, p) in f.params.iter().enumerate() {
            if p.starts_with('$') {
                values.push(args.len() - 1 - i);
            }
        }
        for done in 0..values.len() {
            let Some(Bound::Arg(code, up)) = found(&own, values[done] + done) else {
                return Ok(throw(BROKEN)?);
            };
            let Some(x) = self.single(code, up, &Item::plain(it.v.clone()))? else {
                self.enter(body, &values, done, own, it, out)?;
                return Ok(None);
            };
            own = bind(&own, Bound::Var(x.v));
        }
        Ok(Some((body.clone(), own)))
    }

    /// Binds the results of the $ parameters from `done` on, then runs the body.
    pub fn enter(
        &self,
        body: &Code,
        values: &[usize],
        done: usize,
        own: Env,
        it: &Item,
        out: Out,
    ) -> Run {
        let Some(at) = values.get(done) else {
            return self.eval(body, &own, it.clone(), out);
        };
        let Some(Bound::Arg(code, env)) = found(&own, at + done) else {
            return broken();
        };
        self.eval(code, env, Item::plain(it.v.clone()), &mut |x| {
            let own = bind(&own, Bound::Var(x.v));
            self.enter(body, values, done + 1, own, it, out)
        })
    }

    /// Runs a function written in Rust on every combination of its arguments' results, the first
    /// argument changing fastest.
    #[allow(clippy::too_many_arguments)]
    pub fn native(
        &self,
        name: &'static str,
        args: &[Code],
        left: usize,
        values: &mut Vec<Val>,
        env: &Env,
        it: &Item,
        out: Out,
    ) -> Run {
        if left == 0 {
            if name == "empty" {
                return Ok(());
            }
            return out(self.apply(name, it, values)?);
        }
        self.eval(&args[left - 1], env, Item::plain(it.v.clone()), &mut |x| {
            values[left - 1] = x.v;
            self.native(name, args, left - 1, values, env, it, out)
        })
    }

    pub fn apply(
        &self,
        name: &'static str,
        it: &Item,
        values: &[Val],
    ) -> std::result::Result<Item, Stop> {
        match name {
            "halt" => Err(Stop::Halt(None)),
            "halt_error" => {
                if let Some(code) = values.first()
                    && code.int().is_none()
                {
                    refuse("halt_error", code)?;
                }
                Err(Stop::Halt(
                    Some(it.v.clone()).filter(|v| !matches!(v, Null)),
                ))
            }
            "_match" => Ok(it.with(self.matches(&it.v, values)?)),
            _ => Ok(it.with(native(name, &it.v, values)?)),
        }
    }

    pub fn first(&self, f: &Code, env: &Env, v: Val) -> std::result::Result<Option<Val>, Stop> {
        let label = self.labels.get();
        self.labels.set(label + 1);
        let mut found = None;
        match self.eval(f, env, Item::plain(v), &mut |x| {
            found = Some(x.v);
            Err(Stop::Break(label))
        }) {
            Err(Stop::Break(l)) if l == label => Ok(found),
            Err(e) => Err(e),
            Ok(()) => Ok(found),
        }
    }

    /// The paths f follows from v.
    pub fn paths(&self, f: &Code, env: &Env, v: &Val, out: &mut dyn FnMut(Vec<Val>) -> Run) -> Run {
        let root = Item {
            v: v.clone(),
            at: Some(Rc::new(Place {
                key: None,
                up: None,
                value: v.clone(),
            })),
        };
        self.eval(f, env, root, &mut |x| {
            x.check()?;
            let mut path = vec![];
            let mut at = x.at.as_ref();
            while let Some(p) = at {
                path.extend(p.key.clone());
                at = p.up.as_ref();
            }
            path.reverse();
            out(path)
        })
    }

    pub fn object(
        &self,
        entries: &[(Code, Option<Code>)],
        env: &Env,
        it: &Item,
        done: &mut Vec<(Val, Val)>,
        out: Out,
    ) -> Run {
        let Some((key, value)) = entries.get(done.len()) else {
            return out(it.with(object(done)?));
        };
        let input = Item::plain(it.v.clone());
        self.eval(key, env, input.clone(), &mut |k| {
            let mut with = |v: Val| {
                done.push((k.v.clone(), v));
                let r = self.object(entries, env, it, done, out);
                done.pop();
                r
            };
            match value {
                Some(q) => self.eval(q, env, input.clone(), &mut |x| with(x.v)),
                None => with(index(&it.v, &k.v)?),
            }
        })
    }

    pub fn patterns(
        &self,
        b: &Bindings,
        v: &Val,
        env: &Env,
        then: &mut dyn FnMut(&Env, &Way) -> Run,
    ) -> Run {
        let mut env = env.clone();
        for _ in 0..b.nulls {
            env = bind(&env, Bound::Var(Null));
        }
        for (i, way) in b.ways.iter().enumerate() {
            let result = self.shape(&way.pattern, v, &env, &mut |env| then(env, way));
            match result {
                // The next alternative also takes over from an error further on.
                Err(Stop::Error(_) | Stop::Beyond(_)) if i + 1 < b.ways.len() => {}
                r => return r,
            }
        }
        Ok(())
    }

    pub fn shape(&self, p: &Shape, v: &Val, env: &Env, then: &mut dyn FnMut(&Env) -> Run) -> Run {
        match p {
            Shape::Var => then(&bind(env, Bound::Var(v.clone()))),
            Shape::Array(items) => {
                if !matches!(v, Null | Arr(_)) {
                    let why = format!("expected an array but got: {}", v.typed());
                    return Ok(throw(why)?);
                }
                self.array_shape(items, 0, v, env, then)
            }
            Shape::Object(entries) => self.object_shape(entries, v, env, then),
        }
    }

    pub fn array_shape(
        &self,
        items: &[Shape],
        i: usize,
        v: &Val,
        env: &Env,
        then: &mut dyn FnMut(&Env) -> Run,
    ) -> Run {
        let Some(p) = items.get(i) else {
            return then(env);
        };
        let own = index(v, &int(i))?;
        self.shape(p, &own, env, &mut |env| {
            self.array_shape(items, i + 1, v, env, then)
        })
    }

    pub fn object_shape(
        &self,
        entries: &[(Code, bool, Option<Shape>)],
        v: &Val,
        env: &Env,
        then: &mut dyn FnMut(&Env) -> Run,
    ) -> Run {
        let Some(((key, bound, value), rest)) = entries.split_first() else {
            return then(env);
        };
        self.eval(key, env, Item::plain(v.clone()), &mut |k| {
            let own = index(v, &k.v)?;
            let env = if *bound {
                bind(env, Bound::Var(own.clone()))
            } else {
                env.clone()
            };
            match value {
                Some(p) => self.shape(p, &own, &env, &mut |env| {
                    self.object_shape(rest, v, env, then)
                }),
                None => self.object_shape(rest, v, &env, then),
            }
        })
    }
}

/// Only a mistake in the compiler gives this.
const BROKEN: &str = "broken query code";

pub fn broken() -> Run {
    Ok(throw(BROKEN)?)
}

/// An object from its keys and values; the last value of a repeated key counts.
fn object(entries: &[(Val, Val)]) -> std::result::Result<Val, Thrown> {
    let mut m = BTreeMap::new();
    for (k, v) in entries.iter().rev() {
        let Str(k) = k else {
            return throw(format!(
                "expected a string for object key but got: {}",
                k.typed()
            ));
        };
        m.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Ok(Obj(Rc::new(m)))
}
