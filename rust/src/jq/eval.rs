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
        if let Some(f) = at {
            at = &f.up;
        }
    }
    at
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
    pub fn eval(&self, code: &Ir, env: &Env, it: Item, out: Out) -> Run {
        let marker = 0u8;
        if (&raw const marker as usize) < self.floor {
            return Ok(throw("the query recurses too deeply")?);
        }
        match code {
            Ir::Id => out(it),
            Ir::Const(v) => out(it.with(v.clone())),
            Ir::Pipe(l, r) => match &**l {
                Ir::Id => self.eval(r, env, it, out),
                l => self.eval(l, env, it, &mut |x| self.eval(r, env, x, out)),
            },
            Ir::Comma(l, r) => {
                self.eval(l, env, it.clone(), out)?;
                self.eval(r, env, it, out)
            }
            Ir::Alt(l, r) => {
                let mut found = false;
                self.eval(l, env, it.clone(), &mut |x| {
                    if !x.v.truthy() {
                        return Ok(());
                    }
                    found = true;
                    out(x)
                })?;
                if found {
                    return Ok(());
                }
                self.eval(r, env, it, out)
            }
            Ir::And(l, r) | Ir::Or(l, r) => {
                let and = matches!(code, Ir::And(..));
                self.eval(l, env, Item::plain(it.v.clone()), &mut |x| {
                    if x.v.truthy() != and {
                        return out(it.with(Bool(!and)));
                    }
                    self.eval(r, env, Item::plain(it.v.clone()), &mut |x| {
                        out(it.with(Bool(x.v.truthy())))
                    })
                })
            }
            Ir::If(test, then, other) => self.eval(
                test,
                env,
                Item::plain(it.v.clone()),
                &mut |x| match (x.v.truthy(), other) {
                    (true, _) => self.eval(then, env, it.clone(), out),
                    (false, Some(other)) => self.eval(other, env, it.clone(), out),
                    (false, None) => out(it.clone()),
                },
            ),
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
            Ir::Bind(l, b) => self.eval(l, env, Item::plain(it.v.clone()), &mut |x| {
                self.patterns(b, &x.v, env, &mut |env, way| {
                    self.eval(&way.body, env, it.clone(), out)
                })
            }),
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
            Ir::Break(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                Some(Bound::Label(l)) => Err(Stop::Break(*l)),
                _ => broken(),
            },
            Ir::Def(f, rest) => self.eval(rest, &bind(env, Bound::Function(f.clone())), it, out),
            Ir::Object(entries) => self.object(entries, env, &it, &mut vec![], out),
            Ir::Array(q) => {
                let mut items = vec![];
                self.eval(q, env, Item::plain(it.v.clone()), &mut |x| {
                    items.push(x.v);
                    Ok(())
                })?;
                out(it.with(arr(items)))
            }
            Ir::Iter => {
                if matches!(it.v, Arr(_) | Obj(_)) && !it.intact() {
                    let why = format!("invalid path on iterating against: {}", it.v.typed());
                    return Ok(throw(why)?);
                }
                match &it.v {
                    Arr(items) => {
                        for (i, v) in items.iter().enumerate() {
                            out(it.child(int(i), v.clone()))?;
                        }
                        Ok(())
                    }
                    Obj(m) => {
                        for (k, v) in m.iter() {
                            out(it.child(Str(k.clone()), v.clone()))?;
                        }
                        Ok(())
                    }
                    v => Ok(throw(format!("cannot iterate over: {}", v.typed()))?),
                }
            }
            Ir::Get(k) => {
                let v = index(&it.v, k)?;
                it.check()?;
                out(it.child(k.clone(), v))
            }
            Ir::Index(l, k) => self.eval(k, env, Item::plain(it.v.clone()), &mut |k| {
                self.eval(l, env, it.clone(), &mut |x| {
                    let v = index(&x.v, &k.v)?;
                    x.check()?;
                    out(x.child(k.v.clone(), v))
                })
            }),
            Ir::Slice(l, end, start) => {
                let input = Item::plain(it.v.clone());
                self.eval(start, env, input.clone(), &mut |s| {
                    self.eval(end, env, input.clone(), &mut |e| {
                        self.eval(l, env, it.clone(), &mut |x| {
                            let v = slice(&x.v, &e.v, &s.v)?;
                            x.check()?;
                            let key = obj([("start", s.v.clone()), ("end", e.v.clone())]);
                            out(x.child(key, v))
                        })
                    })
                })
            }
            Ir::Native(name, args) => {
                let mut values = vec![Null; args.len()];
                self.native(name, args, args.len(), &mut values, env, &it, out)
            }
            Ir::Range(args) => {
                let input = Item::plain(it.v.clone());
                self.eval(&args[2], env, input.clone(), &mut |step| {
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
                })
            }
            Ir::Path(f) => self.paths(f, env, &it.v, &mut |path| out(it.with(arr(path)))),
            Ir::GetPath(p) => self.eval(p, env, Item::plain(it.v.clone()), &mut |p| {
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
            Ir::Assign(p, x) => self.eval(x, env, Item::plain(it.v.clone()), &mut |x| {
                let mut v = it.v.clone();
                self.paths(p, env, &it.v, &mut |path| {
                    v = setpath(std::mem::take(&mut v), &arr(path), x.v.clone())?;
                    Ok(())
                })?;
                out(it.with(std::mem::take(&mut v)))
            }),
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
                out(it.with(delpaths(v, &arr(gone))?))
            }
            Ir::Var(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                Some(Bound::Var(v)) => out(it.with(v.clone())),
                _ => broken(),
            },
            Ir::Arg(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                Some(Bound::Arg(code, env)) => self.eval(code, env, it, out),
                _ => broken(),
            },
            Ir::Call(at, args) => {
                let own = look(env, *at);
                match own.as_ref().map(|f| &f.bound) {
                    Some(Bound::Function(f)) => self.call(f, own.clone(), args, env, it, out),
                    _ => broken(),
                }
            }
            Ir::Builtin(at, args) => self.call(&self.functions[*at], None, args, env, it, out),
        }
    }

    pub fn call(
        &self,
        f: &Function,
        mut own: Env,
        args: &[Code],
        env: &Env,
        it: Item,
        out: Out,
    ) -> Run {
        for a in args {
            // An argument that only names one of the caller's is that one, so recursion through
            // recurse(f) does not build a chain.
            own = match &**a {
                Ir::Arg(at) => match look(env, *at).as_ref().map(|f| &f.bound) {
                    Some(b) => bind(&own, b.clone()),
                    None => own,
                },
                _ => bind(&own, Bound::Arg(a.clone(), env.clone())),
            };
        }
        let Some(body) = f.body.get() else {
            return broken();
        };
        let values: Vec<usize> = (0..args.len())
            .filter(|i| f.params[*i].starts_with('$'))
            .map(|i| args.len() - 1 - i)
            .collect();
        self.enter(body, &values, 0, own, it, out)
    }

    /// Binds the results of the $ parameters, then runs the body.
    pub fn enter(
        &self,
        body: &Ir,
        values: &[usize],
        done: usize,
        own: Env,
        it: Item,
        out: Out,
    ) -> Run {
        let Some(at) = values.get(done) else {
            return self.eval(body, &own, it, out);
        };
        let Some(Bound::Arg(code, env)) = look(&own, at + done).as_ref().map(|f| &f.bound) else {
            return broken();
        };
        self.eval(code, env, Item::plain(it.v.clone()), &mut |x| {
            let own = bind(&own, Bound::Var(x.v));
            self.enter(body, values, done + 1, own, it.clone(), out)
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
            return match name {
                "empty" => Ok(()),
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
                "_match" => out(it.with(self.matches(&it.v, values)?)),
                _ => out(it.with(native(name, &it.v, values)?)),
            };
        }
        let left = left - 1;
        match &*args[left] {
            // The common cases, without a callback.
            Ir::Id => values[left] = it.v.clone(),
            Ir::Const(v) => values[left] = v.clone(),
            code => {
                return self.eval(code, env, Item::plain(it.v.clone()), &mut |x| {
                    values[left] = x.v;
                    self.native(name, args, left, values, env, it, out)
                });
            }
        }
        self.native(name, args, left, values, env, it, out)
    }

    pub fn first(&self, f: &Ir, env: &Env, v: Val) -> std::result::Result<Option<Val>, Stop> {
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
    pub fn paths(&self, f: &Ir, env: &Env, v: &Val, out: &mut dyn FnMut(Vec<Val>) -> Run) -> Run {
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
            let mut m = BTreeMap::new();
            for (k, v) in done.iter().rev() {
                let Str(k) = k else {
                    let why = format!("expected a string for object key but got: {}", k.typed());
                    return Ok(throw(why)?);
                };
                m.entry(k.clone()).or_insert_with(|| v.clone());
            }
            return out(it.with(Obj(Rc::new(m))));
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

/// Only a mistake in the compiler gets here.
pub fn broken() -> Run {
    Ok(throw("broken query code")?)
}
