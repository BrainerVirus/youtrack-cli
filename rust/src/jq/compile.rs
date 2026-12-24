//! Resolves the names of a parsed query, and gojq's functions that are written in jq.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::parser::*;
use super::value::Val::{self, Null, Obj, Str};
use super::value::{arr, parse_number};

/// A resolved query. Names are gone: a binding is found by how many newer ones there are.
pub enum Ir {
    Id,
    Const(Val),
    Pipe(Code, Code),
    Comma(Code, Code),
    Alt(Code, Code),
    And(Code, Code),
    Or(Code, Code),
    If(Code, Code, Option<Code>),
    Try(Code, Option<Code>),
    /// Runs the query and binds the patterns to each result for what follows.
    Bind(Code, Bindings),
    Reduce(Code, Code, Bindings),
    Foreach(Code, Code, Bindings),
    Label(Code),
    Break(usize),
    Def(Rc<Function>, Code),
    Object(Vec<(Code, Option<Code>)>),
    Array(Code),
    Iter,
    /// .[constant]
    Get(Val),
    Index(Code, Code),
    /// The value, the end and the start.
    Slice(Code, Code, Code),
    Native(&'static str, Vec<Code>),
    Range([Code; 3]),
    Path(Code),
    GetPath(Code),
    Last(Code),
    Assign(Code, Code),
    Modify(Code, Code),
    Var(usize),
    Arg(usize),
    Call(usize, Vec<Code>),
    Builtin(usize, Vec<Code>),
}

pub type Code = Rc<Node>;

pub struct Node {
    pub ir: Ir,
    /// Whether it has exactly one result, unless it fails. Such code runs without a callback.
    pub one: bool,
}

pub fn node(ir: Ir) -> Code {
    let one = match &ir {
        Ir::Id | Ir::Const(_) | Ir::Get(_) | Ir::Var(_) | Ir::Array(_) | Ir::Modify(..) => true,
        Ir::Pipe(a, b) | Ir::And(a, b) | Ir::Or(a, b) | Ir::Index(a, b) => a.one && b.one,
        Ir::If(a, b, c) => a.one && b.one && c.as_ref().is_none_or(|c| c.one),
        Ir::Slice(a, b, c) => a.one && b.one && c.one,
        Ir::Native(name, args) => *name != "empty" && args.iter().all(|a| a.one),
        Ir::Object(entries) => entries
            .iter()
            .all(|(k, v)| k.one && v.as_ref().is_none_or(|v| v.one)),
        Ir::Assign(_, x) => x.one,
        Ir::Def(_, rest) => rest.one,
        _ => false,
    };
    Rc::new(Node { ir, one })
}

pub struct Function {
    pub params: Vec<String>,
    pub body: OnceCell<Code>,
}

/// The patterns of a binding, each with the code that runs under it. With several (?//) every
/// variable of all of them is null first.
pub struct Bindings {
    pub nulls: usize,
    pub ways: Vec<Way>,
}

pub struct Way {
    pub pattern: Shape,
    pub body: Code,
    /// The third clause of foreach.
    pub extract: Option<Code>,
}

pub enum Shape {
    Var,
    Array(Vec<Shape>),
    /// Key, whether the value itself is bound too, and the pattern for the value.
    Object(Vec<(Code, bool, Option<Shape>)>),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sort {
    Var,
    Label,
    /// A closure parameter.
    Arg,
    Function(usize),
}

pub type Scope = Vec<(String, Sort)>;
pub type Compiled = std::result::Result<Code, String>;

pub const BUILTINS: &str = r#"
def map(f): [.[] | f];
def add(f): [f] | add;
def map_values(f): .[] |= f;
def in(xs): . as $x | xs | has($x);
def abs: if . < 0 then -. else . end;
def not: if . then false else true end;
def select(f): if f then . else empty end;
def recurse: recurse(.[]?);
def recurse(f): def r: ., (f | r); r;
def recurse(f; cond): def r: ., (f | select(cond) | r); r;
def to_entries: [keys[] as $k | {key: $k, value: .[$k]}];
def from_entries: map({ (.key // .Key // .name // .Name): if has("value") then .value else .Value end }) | add // {};
def with_entries(f): to_entries | map(f) | from_entries;
def while(cond; update): def _while: if cond then ., (update | _while) else empty end; _while;
def until(cond; next): def _until: if cond then . else next | _until end; _until;
def repeat(f): def _repeat: f, _repeat; _repeat;
def range($end): _range(0; $end; 1);
def range($start; $end): _range($start; $end; 1);
def range($start; $end; $step): _range($start; $end; $step);
def min_by(f): _min_by(map([f]));
def max_by(f): _max_by(map([f]));
def sort_by(f): _sort_by(map([f]));
def group_by(f): _group_by(map([f]));
def unique_by(f): _unique_by(map([f]));
def arrays: select(type == "array");
def objects: select(type == "object");
def iterables: select(type | . == "array" or . == "object");
def booleans: select(type == "boolean");
def numbers: select(type == "number");
def finites: select(isfinite);
def normals: select(isnormal);
def strings: select(type == "string");
def nulls: select(. == null);
def values: select(. != null);
def scalars: select(type | . != "array" and . != "object");
def combinations: if length == 0 then [] else .[0][] as $x | [$x] + (.[1:] | combinations) end;
def combinations(n): [limit(n; repeat(.))] | combinations;
def walk(f): def _walk: if type == "array" then map(_walk) elif type == "object" then map_values(_walk) end | f; _walk;
def first: .[0];
def first(g): label $out | g | ., break $out;
def last: .[-1];
def last(g): _last(g);
def isempty(g): label $out | (g | false, break $out), true;
def all: all(.);
def all(y): all(.[]; y);
def all(g; y): isempty(g | select(y | not));
def any: any(.);
def any(y): any(.[]; y);
def any(g; y): isempty(g | select(y)) | not;
def limit($n; g): if $n > 0 then label $out | foreach g as $item ($n; . - 1; $item, if . <= 0 then break $out else empty end) elif $n == 0 then empty else error("limit doesn't support negative count") end;
def skip($n; g): if $n > 0 then foreach g as $item ($n; . - 1; if . < 0 then $item else empty end) elif $n == 0 then g else error("skip doesn't support negative count") end;
def nth($n): .[$n];
def nth($n; g): if $n >= 0 then first(skip($n; g)) else error("nth doesn't support negative index") end;
def truncate_stream(f): . as $n | null | f | if .[0] | length > $n then .[0] |= .[$n:] else empty end;
def fromstream(f): foreach f as $pv (null; if .e then null end | $pv as [$p, $v] | if $pv | length == 2 then setpath(["v"] + $p; $v) | setpath(["e"]; $p | length == 0) else setpath(["e"]; $p | length == 1) end; if .e then .v else empty end);
def tostream: path(def r: (.[]? | r), .; r) as $p | getpath($p) | reduce path(.[]?) as $q ([$p, .]; [$p + $q]);
def del(f): delpaths([path(f)]);
def paths: path(..) | select(. != []);
def paths(f): path(.. | select(f)) | select(. != []);
def pick(f): . as $v | reduce path(f) as $p (null; setpath($p; $v | getpath($p)));
def fromdateiso8601: strptime("%Y-%m-%dT%H:%M:%S%z") | mktime;
def todateiso8601: strftime("%Y-%m-%dT%H:%M:%SZ");
def fromdate: fromdateiso8601;
def todate: todateiso8601;
def match($re): if $re | type == "array" then match($re[0]; $re[1]) else match($re; null) end;
def match($re; $flags): _match($re; $flags; false)[];
def test($re): if $re | type == "array" then test($re[0]; $re[1]) else test($re; null) end;
def test($re; $flags): _match($re; $flags; true);
def capture($re): if $re | type == "array" then capture($re[0]; $re[1]) else capture($re; null) end;
def capture($re; $flags): match($re; $flags) | .captures | _captures;
def scan($re): scan($re; null);
def scan($re; $flags): match($re; $flags + "g") | if .captures == [] then .string else [.captures[].string] end;
def splits($re; $flags): .[foreach (match($re; $flags + "g"), null) as {$offset, $length} (null; {start: .next, end: $offset, next: $offset + $length})];
def splits($re): splits($re; null);
def split($re; $flags): [splits($re; $flags)];
def sub($re; str): sub($re; str; null);
def sub($re; str; $flags): reduce match($re; $flags) as {$offset, $length, $captures} ({s: ., r: []}; reduce ($captures | _captures | str) as $s (.i = 0; .r[.i] += .s[.next:$offset] + $s | .i += 1) | .next = $offset + $length) | .r[] + .s[.next:] // .s;
def gsub($re; str): sub($re; str; "g");
def gsub($re; str; $flags): sub($re; str; $flags + "g");
def inputs: try repeat(input) catch if . == "break" then empty else error end;
def INDEX(stream; idx_expr): reduce stream as $row ({}; .[$row | idx_expr | tostring] = $row);
def INDEX(idx_expr): INDEX(.[]; idx_expr);
def JOIN($idx; idx_expr): [.[] | [., $idx[idx_expr]]];
def JOIN($idx; stream; idx_expr): stream | [., $idx[idx_expr]];
def JOIN($idx; stream; idx_expr; join_expr): stream | [., $idx[idx_expr]] | join_expr;
def IN(s): any(s == .; .);
def IN(src; s): any(src == s; .);
"#;

/// The functions written in Rust, with a digit for each number of arguments they take. Those that
/// `call` compiles itself are listed too, for the builtins function.
pub const NATIVES: &str = " empty0 path1 env0 builtins0 input0 modulemeta0 debug1 length0 utf8bytelength0 keys0 has1 add0 toboolean0 tonumber0 tostring0 type0 reverse0 contains1 inside1 indices1 index1 rindex1 startswith1 endswith1 ltrimstr1 rtrimstr1 trimstr1 ltrim0 rtrim0 trim0 explode0 implode0 split1 join1 ascii_downcase0 ascii_upcase0 tojson0 fromjson0 format1 _tohtml0 _touri0 _tourid0 _tocsv0 _totsv0 _tosh0 _tobase640 _tobase64d0 _index2 _slice3 _plus0 _negate0 _add2 _subtract2 _multiply2 _divide2 _modulo2 _alternative2 _equal2 _notequal2 _greater2 _less2 _greatereq2 _lesseq2 flatten0 flatten1 _range3 min0 _min_by1 max0 _max_by1 sort0 _sort_by1 _group_by1 unique0 _unique_by1 sin0 cos0 tan0 asin0 acos0 atan0 sinh0 cosh0 tanh0 asinh0 acosh0 atanh0 floor0 round0 nearbyint0 rint0 ceil0 trunc0 significand0 fabs0 sqrt0 cbrt0 exp0 exp100 exp20 expm10 frexp0 modf0 log0 log100 log1p0 log20 logb0 gamma0 tgamma0 lgamma0 erf0 erfc0 j00 j10 y00 y10 atan22 copysign2 drem2 fdim2 fmax2 fmin2 fmod2 hypot2 jn2 nextafter2 nexttoward2 remainder2 ldexp2 scalb2 scalbln2 yn2 pow2 fma3 infinite0 isfinite0 isinfinite0 nan0 isnan0 isnormal0 setpath2 delpaths1 getpath1 transpose0 bsearch1 gmtime0 localtime0 mktime0 strftime1 strflocaltime1 strptime1 now0 _match3 _captures0 error0 error1 halt0 halt_error0 halt_error1 ";

pub fn native_name(name: &str, args: usize) -> Option<&'static str> {
    let at = NATIVES.find(&format!(" {name}{args} "))? + 1;
    Some(&NATIVES[at..at + name.len()])
}

pub fn operator(op: &str) -> &'static str {
    match op.trim_end_matches('=') {
        "+" => "_add",
        "-" => "_subtract",
        "*" => "_multiply",
        "/" => "_divide",
        "%" => "_modulo",
        "//" => "_alternative",
        "" if op == "==" => "_equal",
        "!" => "_notequal",
        ">" if op == ">" => "_greater",
        "<" if op == "<" => "_less",
        ">" => "_greatereq",
        _ => "_lesseq",
    }
}

pub fn format_function(name: &str) -> Option<&'static str> {
    Some(match name {
        "@text" => "tostring",
        "@json" => "tojson",
        "@html" => "_tohtml",
        "@uri" => "_touri",
        "@urid" => "_tourid",
        "@csv" => "_tocsv",
        "@tsv" => "_totsv",
        "@sh" => "_tosh",
        "@base64" => "_tobase64",
        "@base64d" => "_tobase64d",
        _ => return None,
    })
}

#[derive(Default)]
pub struct Compiler {
    /// Definitions of BUILTINS by name and number of parameters, parsed when first used.
    pub known: HashMap<(String, usize), usize>,
    pub functions: RefCell<Vec<Rc<Function>>>,
}

impl Compiler {
    pub fn compile(&mut self, q: &Query, scope: &mut Scope) -> Compiled {
        let depth = scope.len();
        let mut defs = vec![];
        for d in &q.defs {
            scope.push((d.name.clone(), Sort::Function(d.params.len())));
            let f = Rc::new(Function {
                params: d.params.clone(),
                body: OnceCell::new(),
            });
            self.compile_body(&f, &d.body, scope)?;
            defs.push(f);
        }
        let mut code = self.compile_plain(&q.body, scope)?;
        scope.truncate(depth);
        for f in defs.into_iter().rev() {
            code = node(Ir::Def(f, code));
        }
        Ok(code)
    }

    /// Parameters are bound as closures in order, then the $ ones again as values.
    pub fn compile_body(
        &mut self,
        f: &Function,
        body: &Query,
        scope: &mut Scope,
    ) -> std::result::Result<(), String> {
        let depth = scope.len();
        for p in &f.params {
            scope.push((p.trim_start_matches('$').into(), Sort::Arg));
        }
        for p in f.params.iter().filter(|p| p.starts_with('$')) {
            scope.push((p.clone(), Sort::Var));
        }
        let code = self.compile(body, scope)?;
        scope.truncate(depth);
        let _ = f.body.set(code);
        Ok(())
    }

    pub fn compile_plain(&mut self, body: &Body, scope: &mut Scope) -> Compiled {
        Ok(node(match body {
            Body::Missing => return Err("missing query (try \".\")".into()),
            Body::Term(t) => return self.compile_term(t, scope),
            Body::Bind(l, patterns, r) => {
                let l = self.compile(l, scope)?;
                Ir::Bind(l, self.bindings(patterns, r, None, scope)?)
            }
            Body::Op(op, l, r) => match *op {
                "|" => {
                    let l = self.compile(l, scope)?;
                    Ir::Pipe(l, self.compile(r, scope)?)
                }
                "," => {
                    let l = self.compile(l, scope)?;
                    Ir::Comma(l, self.compile(r, scope)?)
                }
                "//" => {
                    let l = self.compile(l, scope)?;
                    Ir::Alt(l, self.compile(r, scope)?)
                }
                "and" => {
                    let l = self.compile(l, scope)?;
                    Ir::And(l, self.compile(r, scope)?)
                }
                "or" => {
                    let l = self.compile(l, scope)?;
                    Ir::Or(l, self.compile(r, scope)?)
                }
                "=" => {
                    let mut path = vec![];
                    let r = self.compile(r, scope)?;
                    if l.constant_path(&mut path) {
                        Ir::Native("setpath", vec![node(Ir::Const(arr(path))), r])
                    } else {
                        Ir::Assign(self.compile(l, scope)?, r)
                    }
                }
                "|=" => {
                    let r = self.compile(r, scope)?;
                    Ir::Modify(self.compile(l, scope)?, r)
                }
                "==" | "!=" | ">=" | "<=" | ">" | "<" | "+" | "-" | "*" | "/" | "%" => {
                    let r = self.compile(r, scope)?;
                    Ir::Native(operator(op), vec![self.compile(l, scope)?, r])
                }
                update => {
                    let r = self.compile(r, scope)?;
                    scope.push(("$%0".into(), Sort::Var));
                    let l = self.compile(l, scope)?;
                    scope.pop();
                    let f = Ir::Native(operator(update), vec![node(Ir::Id), node(Ir::Var(0))]);
                    Ir::Bind(
                        r,
                        Bindings {
                            nulls: 0,
                            ways: vec![Way {
                                pattern: Shape::Var,
                                body: node(Ir::Modify(l, node(f))),
                                extract: None,
                            }],
                        },
                    )
                }
            },
        }))
    }

    pub fn bindings(
        &mut self,
        patterns: &[Pattern],
        body: &Query,
        extract: Option<&Query>,
        scope: &mut Scope,
    ) -> std::result::Result<Bindings, String> {
        let depth = scope.len();
        if patterns.len() > 1 {
            for p in patterns {
                pattern_names(p, depth, scope);
            }
        }
        let nulls = scope.len() - depth;
        let mut ways = vec![];
        for p in patterns {
            let pattern = self.shape(p, scope)?;
            let body = self.compile(body, scope)?;
            let extract = extract.map(|e| self.compile(e, scope)).transpose()?;
            ways.push(Way {
                pattern,
                body,
                extract,
            });
            scope.truncate(depth + nulls);
        }
        scope.truncate(depth);
        Ok(Bindings { nulls, ways })
    }

    pub fn shape(&mut self, p: &Pattern, scope: &mut Scope) -> std::result::Result<Shape, String> {
        Ok(match p {
            Pattern::Var(name) => {
                scope.push((name.clone(), Sort::Var));
                Shape::Var
            }
            Pattern::Array(items) => Shape::Array(
                items
                    .iter()
                    .map(|p| self.shape(p, scope))
                    .collect::<std::result::Result<_, _>>()?,
            ),
            Pattern::Object(entries) => {
                let mut out = vec![];
                for (key, value) in entries {
                    let mut bound = false;
                    let key = match key {
                        Key::Name(n) => {
                            if n.starts_with('$') {
                                bound = true;
                                scope.push((n.clone(), Sort::Var));
                            }
                            node(Ir::Const(n.trim_start_matches('$').into()))
                        }
                        Key::Text(t) => self.compile_text(t, None, scope)?,
                        Key::Query(q) => self.compile(q, scope)?,
                    };
                    let value = value.as_ref().map(|p| self.shape(p, scope)).transpose()?;
                    out.push((key, bound, value));
                }
                Shape::Object(out)
            }
        })
    }

    pub fn compile_term(&mut self, t: &Term, scope: &mut Scope) -> Compiled {
        self.compile_steps(&t.kind, &t.suffixes, scope)
    }

    /// A term with some of its suffixes. By reference: copies would add up in nested terms.
    pub fn compile_steps(&mut self, kind: &Kind, steps: &[Suffix], scope: &mut Scope) -> Compiled {
        let Some((last, rest)) = steps.split_last() else {
            return self.compile_kind(kind, scope);
        };
        match last {
            Suffix::Index(i) => self.compile_index(kind, rest, i, scope),
            Suffix::Iter => {
                let l = self.compile_steps(kind, rest, scope)?;
                Ok(node(Ir::Pipe(l, node(Ir::Iter))))
            }
            Suffix::Optional => {
                // Only the last step may fail: .a.b? still reports an error of .a.
                let Some((step, before)) = rest.split_last().filter(|(s, _)| !s.is_optional())
                else {
                    let body = self.compile_steps(kind, rest, scope)?;
                    return Ok(node(Ir::Try(body, None)));
                };
                let l = self.compile_steps(kind, before, scope)?;
                let step = match step {
                    Suffix::Index(i) => self.compile_index(&Kind::Identity, &[], i, scope)?,
                    _ => node(Ir::Pipe(node(Ir::Id), node(Ir::Iter))),
                };
                Ok(node(Ir::Pipe(l, node(Ir::Try(step, None)))))
            }
        }
    }

    pub fn compile_index(
        &mut self,
        kind: &Kind,
        steps: &[Suffix],
        i: &Index,
        scope: &mut Scope,
    ) -> Compiled {
        if let Some(k) = i.constant() {
            let l = self.compile_steps(kind, steps, scope)?;
            return Ok(node(Ir::Pipe(l, node(Ir::Get(k)))));
        }
        Ok(node(match i {
            Index::Name(n) => Ir::Get(n.as_str().into()),
            Index::Text(s) => {
                let k = self.compile_text(s, None, scope)?;
                Ir::Index(self.compile_steps(kind, steps, scope)?, k)
            }
            Index::At(q) => {
                let k = self.compile(q, scope)?;
                Ir::Index(self.compile_steps(kind, steps, scope)?, k)
            }
            Index::Slice(start, end) => {
                let mut bound = |q: &Option<Query>| match q {
                    Some(q) => self.compile(q, scope),
                    None => Ok(node(Ir::Const(Null))),
                };
                let (start, end) = (bound(start)?, bound(end)?);
                Ir::Slice(self.compile_steps(kind, steps, scope)?, end, start)
            }
        }))
    }

    /// Joins the parts of a string, each through `f` (tostring without a format).
    pub fn compile_text(&mut self, t: &Text, f: Option<&Kind>, scope: &mut Scope) -> Compiled {
        let parts = match t {
            Text::Plain(s) => return Ok(node(Ir::Const(s.as_str().into()))),
            Text::Parts(parts) => parts,
        };
        let tostring = Kind::Call("tostring".into(), vec![]);
        let f = f.unwrap_or(&tostring);
        let mut codes = vec![];
        // From the last, as gojq compiles an addition: that decides which error comes first.
        for part in parts.iter().rev() {
            let literal = matches!(&part.body, Body::Term(t) if matches!(t.kind, Kind::Text(_)));
            let code = self.compile(part, scope)?;
            codes.push(if literal {
                code
            } else {
                node(Ir::Pipe(code, self.compile_kind(f, scope)?))
            });
        }
        let add = |l, r| node(Ir::Native("_add", vec![l, r]));
        let whole = codes.into_iter().rev().reduce(add);
        whole.ok_or_else(|| "missing query (try \".\")".into())
    }

    pub fn compile_kind(&mut self, k: &Kind, scope: &mut Scope) -> Compiled {
        if let Some(v) = k.constant() {
            return Ok(node(Ir::Const(v)));
        }
        Ok(node(match k {
            Kind::Identity => Ir::Id,
            Kind::Recurse => return self.call("recurse", &[], scope),
            Kind::Const(v) => Ir::Const(v.clone()),
            Kind::Index(i) => return self.compile_index(&Kind::Identity, &[], i, scope),
            Kind::Call(name, args) => return self.call(name, args, scope),
            Kind::Number(n) => Ir::Const(parse_number(n)),
            Kind::Sign(minus, t) => {
                let t = self.compile_term(t, scope)?;
                let f = if *minus { "_negate" } else { "_plus" };
                Ir::Pipe(t, node(Ir::Native(f, vec![])))
            }
            Kind::Format(name, text) => {
                let f = match format_function(name) {
                    Some(f) => Kind::Call(f.into(), vec![]),
                    None => Kind::Call(
                        "format".into(),
                        vec![term(Kind::Text(Text::Plain(name[1..].into())))],
                    ),
                };
                return match text {
                    Some(t) => self.compile_text(t, Some(&f), scope),
                    None => self.compile_kind(&f, scope),
                };
            }
            Kind::Text(t) => return self.compile_text(t, None, scope),
            Kind::Object(entries) => {
                let mut out = vec![];
                for (key, value) in entries {
                    let (key, own) = match key {
                        Key::Name(n) if n.starts_with('$') => {
                            let var = self.call(n, &[], scope)?;
                            // {$foo} is {foo: $foo}, while {$foo: 1} has the value of $foo as key.
                            match value {
                                Some(_) => (var, None),
                                None => (node(Ir::Const(n[1..].into())), Some(var)),
                            }
                        }
                        Key::Name(n) => (node(Ir::Const(n.as_str().into())), None),
                        Key::Text(t) => (self.compile_text(t, None, scope)?, None),
                        Key::Query(q) => (self.compile(q, scope)?, None),
                    };
                    let value = match value {
                        Some(q) => Some(self.compile(q, scope)?),
                        None => own,
                    };
                    out.push((key, value));
                }
                Ir::Object(out)
            }
            Kind::Array(None) => Ir::Const(arr(vec![])),
            Kind::Array(Some(q)) => Ir::Array(self.compile(q, scope)?),
            Kind::If(branches, other) => {
                let mut tests = vec![];
                for (test, then) in branches {
                    let test = self.compile(test, scope)?;
                    tests.push((test, self.compile(then, scope)?));
                }
                let mut other = other.as_ref().map(|q| self.compile(q, scope)).transpose()?;
                for (test, then) in tests.into_iter().rev() {
                    other = Some(node(Ir::If(test, then, other)));
                }
                return other.ok_or_else(String::new);
            }
            Kind::Try(body, catch) => {
                let body = self.compile(body, scope)?;
                let catch = catch.as_ref().map(|q| self.compile(q, scope)).transpose()?;
                Ir::Try(body, catch)
            }
            Kind::Reduce(source, patterns, start, update) => {
                let start = self.compile(start, scope)?;
                let source = self.compile(source, scope)?;
                Ir::Reduce(source, start, self.bindings(patterns, update, None, scope)?)
            }
            Kind::Foreach(source, patterns, start, update, extract) => {
                let start = self.compile(start, scope)?;
                let source = self.compile(source, scope)?;
                let b = self.bindings(patterns, update, extract.as_ref(), scope)?;
                Ir::Foreach(source, start, b)
            }
            Kind::Label(name, body) => {
                scope.push((name.clone(), Sort::Label));
                let body = self.compile(body, scope)?;
                scope.pop();
                Ir::Label(body)
            }
            Kind::Break(name) => {
                let found = scope
                    .iter()
                    .rev()
                    .position(|(n, s)| n == name && *s == Sort::Label);
                Ir::Break(found.ok_or(format!("label not defined: {name}"))?)
            }
            Kind::Group(q) => return self.compile(q, scope),
        }))
    }

    /// The last argument is compiled, and so fails, first.
    pub fn args(
        &mut self,
        args: &[Query],
        scope: &mut Scope,
    ) -> std::result::Result<Vec<Code>, String> {
        let mut out = vec![];
        for a in args.iter().rev() {
            out.push(self.compile(a, scope)?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn call(&mut self, name: &str, args: &[Query], scope: &mut Scope) -> Compiled {
        let n = args.len();
        let found = scope.iter().rev().position(|(own, sort)| {
            own == name
                && match sort {
                    Sort::Function(params) => *params == n,
                    Sort::Arg | Sort::Var => n == 0,
                    Sort::Label => false,
                }
        });
        if let Some(at) = found {
            return Ok(node(match scope[scope.len() - 1 - at].1 {
                Sort::Var => Ir::Var(at),
                Sort::Arg => Ir::Arg(at),
                _ => Ir::Call(at, self.args(args, scope)?),
            }));
        }
        if n == 0 && (name == "$ENV" || name == "env") {
            let vars = std::env::vars_os().filter(|(k, _)| !k.is_empty());
            let text = |s: std::ffi::OsString| -> Rc<str> { s.to_string_lossy().into() };
            let env = vars.map(|(k, v)| (text(k), Str(text(v)))).collect();
            return Ok(node(Ir::Const(Obj(Rc::new(env)))));
        }
        if name.starts_with('$') {
            return Err(format!("variable not defined: {name}"));
        }
        if let Some(at) = self.builtin(name, n)? {
            return Ok(node(Ir::Builtin(at, self.args(args, scope)?)));
        }
        let Some(native) = native_name(name, n) else {
            return Err(format!("function not defined: {name}/{n}"));
        };
        if native == "input" {
            return Err("input(s)/0 is not allowed".into());
        }
        if native == "_last" || native == "path" || native == "getpath" || native == "debug" {
            let arg = self.compile(&args[0], scope)?;
            return Ok(node(match native {
                "path" => Ir::Path(arg),
                "getpath" => Ir::GetPath(arg),
                _ => return Err(format!("function not defined: {name}/{n}")),
            }));
        }
        let mut code = self.args(args, scope)?;
        if native == "_range"
            && let (Some(c), Some(b), Some(a)) = (code.pop(), code.pop(), code.pop())
        {
            return Ok(node(Ir::Range([a, b, c])));
        }
        Ok(node(Ir::Native(native, code)))
    }

    /// The function BUILTINS defines, compiled on first use.
    pub fn builtin(&mut self, name: &str, n: usize) -> std::result::Result<Option<usize>, String> {
        if let Some(at) = self.known.get(&(name.to_string(), n)) {
            return Ok(Some(*at));
        }
        if name == "last" && n == 1 {
            // Written with a private function in gojq.
            return self.special(name, Ir::Last(node(Ir::Arg(0))));
        }
        let start = |line: &&str| {
            let rest = line.strip_prefix("def ").and_then(|l| l.strip_prefix(name));
            let params = |r: &str| match r.strip_prefix('(') {
                Some(r) => r.split(')').next().map_or(0, |p| p.split(';').count()),
                None => 0,
            };
            rest.is_some_and(|r| r.starts_with([':', '(']) && params(r) == n)
        };
        let Some(line) = BUILTINS.lines().find(start) else {
            return Ok(None);
        };
        let def = match Parser::new(line).program() {
            Ok(mut p) if p.query.defs.len() == 1 => p.query.defs.remove(0),
            _ => return Err(format!("broken builtin: {name}")),
        };
        let f = Rc::new(Function {
            params: def.params,
            body: OnceCell::new(),
        });
        let at = self.add(name, n, f.clone());
        self.compile_body(&f, &def.body, &mut vec![])?;
        Ok(Some(at))
    }

    pub fn add(&mut self, name: &str, n: usize, f: Rc<Function>) -> usize {
        let mut all = self.functions.borrow_mut();
        all.push(f);
        self.known.insert((name.into(), n), all.len() - 1);
        all.len() - 1
    }

    pub fn special(&mut self, name: &str, body: Ir) -> std::result::Result<Option<usize>, String> {
        let f = Rc::new(Function {
            params: vec!["g".into()],
            body: OnceCell::new(),
        });
        let _ = f.body.set(node(body));
        Ok(Some(self.add(name, 1, f)))
    }
}

/// The names a pattern binds that are not bound since `from`.
pub fn pattern_names(p: &Pattern, from: usize, scope: &mut Scope) {
    let mut add = |name: &String| {
        if !scope[from..].iter().any(|(n, _)| n == name) {
            scope.push((name.clone(), Sort::Var));
        }
    };
    match p {
        Pattern::Var(name) => add(name),
        Pattern::Array(items) => {
            for p in items {
                pattern_names(p, from, scope);
            }
        }
        Pattern::Object(entries) => {
            for (key, value) in entries {
                if let Key::Name(n) = key
                    && n.starts_with('$')
                {
                    pattern_names(&Pattern::Var(n.clone()), from, scope);
                }
                if let Some(p) = value {
                    pattern_names(p, from, scope);
                }
            }
        }
    }
}
