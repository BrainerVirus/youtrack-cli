package parity

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"log"
	"math"
	"math/big"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// apiCases are the parity cases of `ytrack api`, and of --jq and --template on
// a list command.
var apiCases = [][]string{
	{"api", "--help"},
	{"api"},
	{"api", "/users/me", "extra"},
	{"api", "/users/me"},
	{"api", "users/me"},
	{"api", "/api/users/me/"},
	{"api", "/users/me", "--fields", "login,fullName"},
	{"api", "/issues?fields=id,idReadable&$top=1"},
	{"api", "/issues?fields=id", "--fields", "id"},
	{"api", "/issues", "--fields", "idReadable,reporter(login),customFields(name,value(name))"},
	{"api", "/issues"},
	{"api", "/issues", "--paginate"},
	{"api", "/issues", "--paginate", "--slurp", "--fields", "idReadable"},
	{"api", "/issues?$top=1", "--paginate", "--fields", "idReadable,summary"},
	{"api", "/issues?$skip=1&$top=5&query=x", "--paginate", "--fields", "idReadable", "--jq", ".[].idReadable"},
	{"api", "/issues?$top=x", "--paginate"},
	{"api", "/issues?$skip=-1", "--paginate"},
	{"api", "/issues?$top=0", "--paginate"},
	{"api", "/users/me", "--paginate"},
	{"api", "/issues", "--slurp"},
	{"api", "/issues", "--paginate", "-X", "POST"},
	{"api", "/nope"},
	{"api", "/nope", "--silent"},
	{"api", "/issues/NOPE-1"},
	{"api", "/plain"},
	{"api", "/plain", "--jq", "."},
	{"api", "/plain", "--silent"},
	{"api", "/users/me", "--silent"},
	{"api", "/issues", "-X", "get", "-f", "query=project: NSR #Unresolved", "--fields", "idReadable"},
	{"api", "/issues", "-f", "query=x"},
	{"api", "/issues", "-F", "$top=1", "-f", "fields=id"},
	{"api", "/issues", "-X", "GET", "-F", "$top=1", "-f", "query=a+b&c=d", "-F", "x[]=1", "-F", "x[]=true", "-F", "x[]=null"},
	{"api", "/issues", "-X", "GET", "-F", "a[b]=1"},
	{"api", "/issues", "-F", "project[id]=0-12", "-f", "summary=New <issue> & \"more\""},
	{"api", "/issues", "-F", "project[id]=0-12", "-f", "summary=x", "--fields", "summary,project(id)"},
	{"api", "/issues/NSR-40/comments", "-f", "text=Hello", "--fields", "text", "--jq", ".text"},
	{"api", "/issues/NSR-40/comments/4-1", "-X", "DELETE"},
	{"api", "/issues/NSR-40/comments", "--input", "missing.json"},
	{"api", "/issues/NSR-40/comments", "--input", "."},
	{"api", "/issues/NSR-40/comments", "-F", "text=@missing.txt"},
	{"api", "/issues/NSR-40/comments", "--input", "-", "-F", "x=@-"},
	{"api", "/issues/NSR-40/comments", "--input", "-"},
	{"api", "/issues", "-f", "novalue"},
	{"api", "/issues", "-f", "=x"},
	{"api", "/issues", "-f", ""},
	{"api", "/issues", "-f", "a=1", "-f", "a=2"},
	{"api", "/issues", "-f", "a=1", "-f", "a[]=2"},
	{"api", "/issues", "-f", "a=1", "-f", "a[b]=2"},
	{"api", "/issues", "-F", "a=1", "-f", "a[][b]=2"},
	{"api", "/nope", "-F", "a[][x]=1", "-F", "a[][y]=2", "-F", "a[][x]=3", "-f", "b[]", "-F", "c[d][e]=-7", "-F", "f=1.5", "-F", "g=@"},
	{"api", "/issues", "-H", "nocolon"},
	{"api", "/issues", "-H", ":x"},
	{"api", "/issues", "-H", "Bad Name: x"},
	{"api", "/issues/NSR-40/comments", "-f", "text=x", "-H", "Content-Type: text/plain"},
	{"api", "/issues", "-X", "A B"},
	{"api", "/users/me", "-X", "HEAD"},
	{"api", "/users/me", "-X", "PATCH"},
	{"api", "https://elsewhere.example/api/users/me"},
	{"api", "/issues?x=http://a"},
	{"api", "/issues/%zz"},
	{"api", "/issues/a b"},
	{"api", "/issues/ü?fields=id"},
	{"api", "/issues?query=ü<>\"{}|\\^`&fields=id"},
	{"api", "/issues?query=a b"},
	{"api", "/issues#x"},
	{"api", "/users/me", "--jq", ".", "--template", "x"},
	{"api", "/users/me", "--jq", ""},
	{"api", "/users/me", "--template", ""},
	{"api", "/users/me", "--jq", ".login"},
	{"api", "/users/me", "--template", "{{.login}}"},
	{"issue", "list", "--json", "idReadable,summary", "--jq", ".[].idReadable"},
	{"issue", "list", "--json", "idReadable,summary", "--jq", "map({(.idReadable): .summary}) | add"},
	{"issue", "list", "--json", "idReadable,summary", "--jq", ".[.idReadable"},
	{"issue", "list", "--json", "idReadable", "--jq", ".[] | nope"},
	{"issue", "list", "--json", "idReadable", "--jq", ".idReadable"},
	{"issue", "list", "--jq", "length"},
	{"issue", "list", "--json", "idReadable", "--jq", ""},
	{"issue", "list", "--json", "idReadable,summary,updated", "--template", `{{range .}}{{tablerow .idReadable (truncate 20 .summary) (timeago .updated)}}{{end}}`},
	{"issue", "list", "--json", "idReadable,tags", "--template", `{{range .}}{{.idReadable}}: {{join ", " .tags}}{{"\n"}}{{end}}`},
	{"issue", "list", "--json", "idReadable", "--template", `{{range .}}{{.idReadable}`},
}

// document is what docServer answers with at /api/doc.
const document = `{"n":1,"f":2.5,"s":"Grüße <a&b> \"q\"","nul":null,"t":true,"e":"","big":12345678901234567890,"small":0.0000001,"neg":-3,
 "a":[3,1,2],"nested":[[1,[2]],[3]],"o":{"b":2,"a":1,"c":{"d":[1,{"e":null}]}},"dates":["2026-10-06T07:00:00Z","2020-01-01T00:00:00+02:00"],
 "items":[{"id":"A-1","name":"one","tags":["x","y"],"v":10,"when":"2026-10-06T07:00:00Z"},{"id":"A-2","name":"two","tags":[],"v":5.25,"when":"2025-02-03T04:05:06Z"},{"id":"B-3","name":"thrée","tags":["y"],"v":null,"when":null}],
 "html":"<p>\u2028</p>","csv":["a\"b",1,null,true,"c,d"],"wide":"日本語テキスト","ctl":"a\u0001\u001b[31mb\tc\nd\u007f","stamp":1791270000000}`

type twoBuilds struct{ golang, rust string }

// builds returns the two binaries PARITY_GO and PARITY_PORTS name.
func builds(t *testing.T) twoBuilds {
	t.Helper()
	golang := os.Getenv("PARITY_GO")
	_, rust, _ := strings.Cut(strings.Split(os.Getenv("PARITY_PORTS"), ",")[0], "=")
	if golang == "" || rust == "" {
		t.Skip("set PARITY_GO=<path> and PARITY_PORTS=<name>=<path>")
	}
	return twoBuilds{golang, rust}
}

type invocation struct {
	url, stdin string
	env        []string
	args       []string
}

var lookup = regexp.MustCompile(`(lookup \S+) on \S+:53:`)

const fakeToken = "perm-s3cr3t"

// runAt runs one binary against a loopback server and hides the server's port.
// HOME is an empty directory, so there is no configuration.
func runAt(t *testing.T, bin string, in invocation) outcome {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 60*time.Second)
	defer cancel()
	dir := t.TempDir()
	cmd := exec.CommandContext(ctx, bin, in.args...)
	cmd.Dir = dir
	cmd.Env = append(append(osEnv(),
		"HOME="+dir, "PATH="+os.Getenv("PATH"), "TZ=UTC",
		"YTRACK_HOST="+in.url, "YTRACK_TOKEN="+fakeToken, "YTRACK_NO_UPDATE_NOTIFIER=1",
	), in.env...)
	var stdout, stderr bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = strings.NewReader(in.stdin), &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	// Go words the error for a body that timed out in three ways, as it happens.
	const reading = " (Client.Timeout or context cancellation while reading body)"
	clean := strings.NewReplacer(in.url, "http://fake",
		"net/http: request canceled"+reading, "context deadline exceeded",
		"context deadline exceeded"+reading, "context deadline exceeded").Replace
	// Go also names the DNS server it asked.
	errors := lookup.ReplaceAllString(clean(stderr.String()), "$1:")
	return outcome{stdout: clean(stdout.String()), stderr: errors, code: cmd.ProcessState.ExitCode()}
}

// same runs both builds on every line of a list at once and compares them.
func same(t *testing.T, list []string, in func(line string) invocation) {
	t.Helper()
	b := builds(t)
	gate := make(chan struct{}, 8)
	for _, line := range list {
		t.Run(line, func(t *testing.T) {
			t.Parallel()
			gate <- struct{}{}
			defer func() { <-gate }()
			compare(t, runAt(t, b.rust, in(line)), runAt(t, b.golang, in(line)))
		})
	}
}

// docServer answers every request with the text docs has for its path, and
// with an empty list for a page after the first.
func docServer(t *testing.T, docs map[string]string) string {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		if skip := r.URL.Query().Get("$skip"); skip != "" && skip != "0" {
			_, _ = io.WriteString(w, "[]")
			return
		}
		_, _ = io.WriteString(w, docs[r.URL.Path])
	}))
	t.Cleanup(srv.Close)
	return srv.URL
}

// lines splits a list with one entry a line.
func lines(s string) []string { return strings.Split(strings.Trim(s, "\n"), "\n") }

// queries are jq expressions run on document.
const queries = `
.
.n
.f
.big
.small
.neg
.a
.o
.s
.nul
.t
.wide
.ctl
.html
.csv
.nope
.nope.x
.items[].id
.items[0]
.items[-1].name
.items[5]
.items[1:]
.items[:1]
.items[-2:-1]
.a[1.7]
.a[:1.2]
.wide[1:3]
.wide[1]
.s.x
.a.x
.o[0]
.n[0]
.n[]
.a["x"]
.a[null]
.a[[1,2]]
.a[{}]
.["o"]["a"]
."o"."a"
.o."\("a")"
.o["a","b"]
.o.a?
.s.x?
.a.x?, 1
[.[]?]
[.s[]?]
.nope[]?
.[
.items[
.a b
.a |
| .a
.a ||
.a == 1 == 2
.a = 1 = 2
{a:1
{a 1}
{1:2}
[1,2
"abc
"a\qb"
"a\u12"
"\(1"
"a\(1)b\(.n + )"
'a'
@foo
@foo "x\(1)"
$x
$x::y
a::b
.a as x | 1
.a as [$x | 1
.a as {b} | 1
. as [] | 1
if . then 1
if . then 1 else 2
if . then 1 elif 2
try
reduce .a as $x (0; .)
foreach .a as $x (0; .; .; .)
def f: 1
def f: 1;
def f 1; f
def f(: 1; f
label x | 1
break
break $x
1.2.3
1a
.1.
1e
..a
.. .a
..["n"]?
.a.
.é
é
&
.a & .b
.a !
$
@
%
)
]
}
;
:
,
1 as $x
import "a" as b; 1
include "a"; 1
import "a" as $b; .
module {a:1}; 1
module {a}; 1
# comment
.n # comment
.n #
nope
nope(1)
nope(1;2)
.a | nope
[.a[] | foo(1)]
map
map(1;2)
input
inputs
debug
debug("x")
stderr
input_filename
$__loc__
$__prog_args
getpath
length
.a | length
.s | length
.o | length
.neg | length
.t | length
.nul | length
.a | add
.nested | add
.csv | add
.o | keys
.a | keys
.s | keys
.o | to_entries
.o | with_entries(.value |= tostring)
.o | del(.a)
.o | del(.a, .c.d[0])
.o | del(.c.d[0,1])
.a | del(.[1,2])
.a | del(.[0:2])
del(.a, .items, .o)|keys
.o | delpaths([["a"],["c","d"]])
.o | delpaths(1)
.o | delpaths([1])
.o | to_entries | from_entries
.items | map(.v)
.items | map(select(.v))
.items | map(select(.v > 5)) | length
.items | sort_by(.v)
.items | sort_by(-.v)
.items | sort_by(.name) | map(.id)
.items | group_by(.tags | length) | map(length)
.items | unique_by(.tags) | map(.id)
.items | min_by(.v), max_by(.v)
.items | map({(.id): .v}) | add
.items | map({id, n: .name})
.items | INDEX(.id) | keys
.items[] | [.id, .v] | @tsv
.items[] | [.id, .v, .name] | @csv
.items[] | "\(.id): \(.v)"
.items[] | @text "x \(.tags)"
.items[] | @json "x \(.tags)"
.items[] | @html "<b>\(.tags)</b>"
.s | @html
.s | @uri
.s | @sh
.a | @sh
.o | @sh
.csv | @csv
.csv | @tsv
.o | @csv
.nested | @csv
.s | @base64
.s | @base64 | @base64d
"a%20b%zz" | @urid
"a%20b+" | @urid
"!!!" | @base64d
"YQ" | @base64d
"_" | @base64d
"/wA=" | @base64d
.s | @json
.o | @text
.o | tojson
.big | tojson
.f | tojson
[.small, .big, .f, 1.0, 1e21, 1e-7, 100000000000000000000, 1.5e300]
1e1000
[1e1000]
-1e1000
nan
[nan]
nan | tostring
[nan] | tostring
infinite
[infinite]
infinite | tostring
nan < nan, nan == nan, nan > nan
[nan] | sort
9007199254740993
9223372036854775807 + 1
9223372036854775807 * 2
-9223372036854775808 - 1
170141183460469231731687303715884105728 * 340282366920938463463374607431768211456
reduce range(1;40) as $i (1; . * $i)
100000000000000000000000000000000000000000000 % 7, 100000000000000000000000000000000000000000000 / 10
5 / 2, 4 / 2, 5 % 3, -5 % 3, 5.5 % 2
1 / 0
1 % 0
.n / 0
.n % 0
1.5 / 0
0.1 + 0.2
[0.1 + 0.2]
.n + 1
[.n + 1]
[.n, 1, 1.0, 1.50]
"1.50" | tonumber
[("1.50","0x1","1e3"," 1","-5","") | try tonumber catch .]
"1.50" | fromjson
["1.50", "[1.10,2]"] | map(fromjson)
"{\"a\":1e5}" | fromjson
"" | fromjson
"{" | fromjson
"[1,2" | fromjson
"{} x" | fromjson
"nope" | fromjson
"'a'" | fromjson
.s | tonumber
.o | tonumber
.a + .o
.a - 1
.a - [1]
.o * .o
.o * {c:{z:1}}
.s * 2 | length
.s * 0
.s * -1
"ab" * 1.9
"ab" * 3000000000
.a * 2
.s / "e"
"abc" / ""
.o / 1
.t + 1
.nul + 1
-.s
-(.n)
+.s
+.n
- .f
-1, - 1, -(1)
[.a[] | -.]
.t and .nul, .t or .nul, (.t | not)
.nul // "d"
.nope // empty
(.items[].v // 0)
[.items[].v] // 1
(false, null, 1) // 2
(false, null) // (3, 4)
empty // 5
first(empty) // 6
error("x") // 1
[.a[] | if . > 1 then "big" elif . == 1 then "one" else "?" end]
if .nul then 1 end
if (true,false) then 1 else 2 end
.a | map(. * 2) | add / length
[limit(2; .a[])]
[limit(0; .a[])]
[limit(-1; .a[])]
[skip(1; .a[])]
skip(-1; 1)
nth(1; .a[])
nth(5; .a[])
nth(-1; .a[])
.a | nth(1), first, last
[first(.a[]), last(.a[])]
first(empty)
last(empty)
[range(5)], [range(2;5)], [range(0;10;3)], [range(5;0;-2)], [range(0;1;0.3)]
[range(0;3;0)]
range("a")
[range(1,2;3,4)]
[.a[] as $x | .a[] as $y | $x * $y] | add
. as {n: $x, a: [$y, $z]} | [$x, $y, $z]
. as {$n, a: [$y]} | [$n, $y]
. as {"n": $x, ("f", "s"): $y} | [$x, $y]
. as {$a: [$q]} | [$a, $q]
. as [$x] | $x
.n as [$x] | $x
.items[] as {id: $i, $v} | [$i, $v]
[[1,2]] | .[] as [$a] ?// $a | [$a]
[[1],2,{"a":3}] | [.[] as [$a] ?// {a: $a} ?// $a | [$a]]
[3] | . as [$a] ?// $b | if $a != null then error("e") else {$a, $b} end
reduce .a[] as $x (0; . + $x)
reduce .a[] as $x (0; empty)
reduce empty as $x (5; .)
reduce .o as {$a, $b} (0; $a + $b)
[foreach .a[] as $x (0; . + $x)]
[foreach .a[] as $x (0; . + $x; [$x, .])]
[foreach range(5) as $i (0; . + $i; select(. % 2 == 0))]
try error("x") catch .
try error({a:1}) catch .a
try error catch .
try error(null) catch .
error(null)
error
error("msg")
error({a: 1})
error("a\nb")
1, error("late")
.a[] | if . == 1 then error("at 1") else . end
[.a[] | try if . == 1 then error("x") else . end catch "c"]
try (1, error("y"), 3) catch .
(try 1 catch 2) | error("z")
.a[]?.b
.n?
try error("x") catch error("y")
error("x")?
[.a[] | (1 / (. - 1))?]
.s | ltrimstr("Gr"), rtrimstr("\""), trimstr("G"), startswith("Gr"), endswith("x")
.s | startswith(1)
.n | startswith("a")
.s | ascii_downcase, ascii_upcase, explode[0:3], (explode | implode)
.a | implode
.s | split(" ")
.s | split(" ", "b")
.s | split(1)
"a, b,c" | split(", *"; null)
"a1b22c" | [splits("[0-9]+")]
"  x " | trim, ltrim, rtrim
.n | trim
.a | join(",")
.csv | join("-")
.nested | join(",")
.items | map(.name) | join(", ")
[] | join(",")
.s | test("GR"), test("gr"; "i"), test("^Gr")
.s | test("(")
.s | test("a"; "x")
.s | test(1)
.n | test("a")
.s | [match("(?<x>[a-z])(\\w)?"; "g") | [.offset, .length, .string, (.captures | length)]]
.s | match("nope")
.s | match("e")
.wide | match("本(?<k>.)")
.wide | [match(""; "g").offset]
"abc" | [match("b*"; "g") | [.offset, .length]]
"foo bar" | capture("(?<a>\\w+) (?<b>\\w+)")
"foo bar" | [scan("\\w+")], [scan("(o)(.)")]
"foo bar" | sub("o"; "0"), gsub("o"; "0"), gsub("(?<l>[a-z])"; "<\(.l)>"), gsub("^"; ">"), gsub(""; "-")
"foo" | gsub("o"; "a", "b")
"aXbX" | gsub("x"; "-"; "i")
"a.b" | gsub("\\."; "")
"test" | test("[")
"test" | test("a**")
"test" | test("*")
"test" | test("a{2,1}")
"test" | test("a{1001}")
"test" | test("\\")
"test" | test("\\q")
"test" | test("(?<n>a")
"test" | test("(?<=a)b")
"test" | test("(?=a)")
"test" | test("[z-a]")
"test" | test("[[:foo:]]")
"test" | test("\\p{Foo}")
"test" | test("a)")
"test" | test("(?P<n>a)(?P<n>b)")
"test" | test("(?z)a")
"ÀÉ straße" | [scan("\\p{L}+")], [scan("\\p{Lu}")], test("STRASSE"; "i"), test("àé"; "i")
"a\nb" | [scan("^\\w$")], [scan("(?m)^\\w$")], test("a.b"), test("a.b"; "m")
"2026-10-06" | capture("(?<y>\\d{4})-(?<m>\\d{2})") | .y, .m
"aaa" | [match("a+?"; "g").length], [match("a{2}"; "g").length], [match("(a|aa)+").length]
"ab" | [match("(a)|(b)"; "g") | [.captures[].string]]
"x" | test("\\x78"), test("\\x{78}"), test("\\Qx\\E"), test("[^a-w]"), test("\\170")
.o | has("a"), has("z")
.a | has(0), has(9)
.a | has("x")
.o | has(0)
.nul | has(0)
"a" | in({"a":1})
.a | contains([1]), inside([1,2,3,4]), index(1), rindex(2), indices(1), indices([1,2])
.s | contains("a&b"), index("a"), rindex("e"), indices("e")
.o | contains({a:1}), contains({c:{d:[1]}})
.n | contains("a")
.nested | flatten, flatten(1), flatten(0)
.nested | flatten(-1)
.nested | flatten("a")
.a | min, max, sort, reverse, unique
.s | sort
.s | reverse
.o | sort_by(.x)
[3,"a",null,true,false,{},[],1.5] | sort
[{"b":1},{"a":2},{"a":1,"b":0}] | sort
.a | any, all, any(. > 2), all(. > 0)
any(.a[]; . == 1), all(.a[]; . == 1)
[.. | numbers] | length
[..] | length
[.[] | type]
.[] | scalars
[.[] | arrays | length]
[.[] | strings | length]
.a | tostring, tojson, (tostring | fromjson)
.o | walk(if type == "number" then . + 1 else . end)
.nested | walk(if type == "array" then sort else . end)
.a | transpose
.nested | transpose
.a | sort | bsearch(2), bsearch(0), bsearch(9)
.n | bsearch(1)
.a |= sort | .a
.a[] |= . + 1 | .a
.a[1:] |= map(. * 2) | .a
.a[0] = 9 | .a
.a[5] = 9 | .a
.a[-1] = 9 | .a
.a[-9] = 9
.a["x"] = 9
.s.x = 9
.n[0] = 9
.nope.x[2].y = 1 | .nope
.a[1:2] = [7,8,9] | .a
.a[1:2] = 1
.a += [4] | .a
.n += 1 | .n
.n -= 1 | .n
.n *= 3 | .n
.n /= 2 | .n
.a[0] %= 2 | .a
.nul //= "d" | .nul
.n += (1, 2) | .n
(.a, .o.a) = 0 | [.a, .o]
(.a[] | select(. > 1)) |= empty | .a
.items[].v |= (. // 0) | [.items[].v]
.items |= map(.id) | .items
.o | map_values(select(type == "number"))
.o | .c.d[1].e |= 5
.o | to_entries[] | select(.key == "a") | .value
[path(..)] | length
[paths] | length
[paths(type == "number")] | length
path(.a[0], .o.c.d[1:2], .s)
path(.a[] | select(. > 1))
path(first(.a[], .n))
path(.a | first, last)
path(.nope // .n)
path(if .n then .a else .o end)
path(getpath(["o","c"]) | .d)
path(1 | .a)
path(.a | map(.))
path([.a][0])
path(.n + 1)
[path(limit(2; .a[]))]
pick(.o.c.d[0])
pick(.a[1])
getpath(["o","c","d",1])
getpath(["s","x"])
getpath(1)
setpath(["o","x"]; 1) | .o
setpath([]; 1)
setpath(1; 1)
setpath([true]; 1)
.a | setpath([true]; 1)
.a | to_entries
.dates | map(fromdate)
.dates[0] | fromdate | todate
.dates[0] | strptime("%Y-%m-%dT%H:%M:%SZ")
.dates[0] | strptime("%Y-%m-%dT%H:%M:%SZ") | mktime
.dates[0] | strptime("%Y")
.s | fromdate
.n | fromdate
0 | todate, gmtime, localtime, strftime("%A %d %B %Y %j %U %V %W %u %w %y %C %e %k %l %I %p %P %M %S %s %f %Z %z %:z %::z %:::z %% %n%t| %G %g %h %c %D %F %T %R %r %x %X %v %+")
1791270000.75 | todate, gmtime, strftime("%-d/%-m %_d %5Y %^a %#B %010d %-H %03S|%5e|%-j"), strflocaltime("%H:%M %Z %z")
1791270000 | strftime("%Q %E"), strftime("%"), strftime("%5"), strftime("%:x")
"a" | strftime("%Y")
1 | strftime(1)
[2026,9,6,7,8,9.5,2,278] | mktime, todate, strftime("%c")
[2026,13,40] | mktime
["a"] | mktime
1e20 | gmtime
"10:11 PM 5 Oct 2026" | strptime("%I:%M %p %d %b %Y")
"2026-W41-2" | strptime("%G-W%V-%u")
"2026 40 2" | strptime("%Y %U %w"), strptime("%Y %W %w")
"2026 40" | strptime("%Y %U"), strptime("%Y %W")
"2026 0 5" | strptime("%Y %U %w"), strptime("%Y %W %w")
"2026 54" | strptime("%Y %U")
"2026 54" | strptime("%Y %W")
"2026 278" | strptime("%Y %j") | mktime
"2026-10-06 +0530" | strptime("%F %z")
"2026-10-06 +05:30" | strptime("%F %:z")
"2026-10-06 UTC" | strptime("%F %Z")
"x" | strptime("%Q")
"2026-10-06x" | strptime("%F")
"13" | strptime("%m")
now | type
[1,1.5,-1.5,2.5] | map(floor, ceil, round, trunc, fabs, sqrt)
[1,2] | map(pow(.; 2), log, exp, log2, exp2, log10, exp10)
[8,0.5] | map(cbrt, significand, logb, frexp, modf, gamma, lgamma, tgamma)
.n | sin, cos, atan
"a" | sin
pow("a"; 2)
pow(2; "a")
atan2(1; 2), fmin(1; 2), fmax(1; 2), fmod(5; 3), hypot(3; 4), ldexp(1; 3), scalb(1; 3), scalbln(1; 3), copysign(1; -2), drem(5; 3), nextafter(1; 2), fma(2; 3; 4)
[1, nan, infinite, 1e-310, 0] | map(isnan, isinfinite, isnormal, isfinite)
[[1,2],[3,4]] | [combinations]
[0,1] | [combinations(2)]
[.a | tostream]
[.a | truncate_stream(1; tostream)]
fromstream(.o | tostream)
[1 | while(. < 50; . * 3)], [1 | until(. > 50; . * 3)], [limit(3; 1 | repeat(. * 2))]
1 | [recurse(if . < 3 then . + 1 else empty end)]
.o | [recurse | numbers]
def f: .n; f
def f(g): g + 1; f(.n)
def f($a; $b): $a + $b; f(1; 2)
def f($a; $b): [$a, $b]; f(1, 2; 3, 4)
def f(g): def h: g; h; f(.n)
def fac: if . <= 1 then 1 else . * (. - 1 | fac) end; 20, 25 | fac
def f: def g: 3; g; f, f
def f(x): x | x; 2 | f(. * .)
[.a[] | . as $x | def f: $x; f]
label $out | .a[] | if . == 1 then break $out else . end
label $a | label $b | 1, break $a, 2
[label $f | range(10) | ., (select(. == 3) | break $f)]
[1,2] | {a: .[]}
{a: (1, 2), b: (3, 4)}
{"a b": 1, "c\(1)": 2, ("d", "e"): 3, @base64 "x": 4}
{"c\(1)"}
{(.s): 1}
{(1): 2}
{a: 1, a: 2}
{if: 1, then: 2, and: 3}
{$x}
.n as $x | {$x, y: $x}
.s as $k | {$k: 1}
{a: 1 | . + 1}
{a: 1, }
{n, "f", o: .o.a}
[.[] | numbers, strings] | length
"\(1, 2) \(3, 4)"
"\(.a) \(.o) \(.nul) \(.f) \(.big)"
"\u00e9\ud83d\ude00\ud800 \t"
"tab	in"
ascii
@base32
"a" | @base32d
env | type
env.TZ, $ENV.TZ
builtins | length
builtins | map(select(startswith("s"))) | sort
halt
1, halt, 2
halt_error
"bye" | halt_error
{a: 1} | halt_error(1)
"x" | halt_error("a")
.a | IN(1, 2)
.a[] | IN(1, 2)
IN(.a[]; 1, 9)
.items | [JOIN({"A-1": 7}; .id)] | length
.a | splits("a")
getpath(["a", 0, "b"])
ltrimstr(1)
tojson | fromjson | .n
.n | tojson, tostring, type
[.n, .f] | tojson
toboolean
"true", "x" | toboolean
modulemeta
"a" | modulemeta
.items | map(.id | split("-") | .[1] | tonumber) | add
.items | map(select(.tags | index("y"))) | map(.id)
.items[] | select(.name | test("^t")) | .id
.items | length as $n | map(.v // 0) | add / $n
.a | .[1:][0]
.a | first = 5
.items | .[0].tags += ["z"] | .[0]
[limit(3; range(1000000000))]
last(range(100000))
reduce range(100000) as $i (0; . + $i)
[range(100000)] | length
0 | until(. >= 20000; . + 1)
[1 | recurse(if . < 5000 then . + 1 else empty end)] | length
`

// TestParityQueries runs every query with its output not on a terminal.
func TestParityQueries(t *testing.T) {
	t.Parallel()
	url := docServer(t, map[string]string{"/api/doc": document})
	list := append(lines(queries), ".a\n| map(\n.x)", ".a\n| map(\n)", "\n\n.[", " ", "# only")
	same(t, list, func(q string) invocation {
		return invocation{url: url, args: []string{"api", "/doc?fields=x", "--jq", q}}
	})
}

// TestParityMath sweeps the math functions. Those of exact must print the same
// digits; the others come from another library and may differ in the last ones.
func TestParityMath(t *testing.T) {
	t.Parallel()
	url := docServer(t, map[string]string{"/api/doc": document})
	exact := "floor ceil round trunc sqrt fabs cbrt log log10 logb significand fmod drem ldexp"
	others := "log2 sin cos tan asin acos atan sinh cosh tanh asinh acosh atanh exp exp2 exp10 expm1 log1p gamma tgamma lgamma erf erfc j0 j1 y0 y1 atan2 hypot pow jn yn"
	query := func(f string) string {
		if slices.Contains([]string{"pow", "fmod", "drem", "ldexp", "atan2", "hypot", "jn", "yn"}, f) {
			return "(0.3, 1, 2, 3.7, 9, 10) as $a | (0.7, 1, 2.2, 5, 12, -3) as $b | [" + f + "($a; $b)] | tostring"
		}
		return "0.1, 0.37, 0.5, 0.9, 1, 1.5, 2, 2.7, 3.3, 5, 7.25, 10, 12.5, 33, 100.1, 1000, -0.3, -1.5, -4.2, 1e-9, 1e9 | [" + f + "] | tostring"
	}
	run := func(f string) invocation {
		return invocation{url: url, args: []string{"api", "/doc?fields=x", "--jq", query(f)}}
	}
	same(t, strings.Fields(exact), run)
	same(t, []string{"(0.3, 2, 3.7, 10) as $a | range(-6; 25) as $b | [pow($a; $b)] | tostring"}, func(q string) invocation {
		return invocation{url: url, args: []string{"api", "/doc?fields=x", "--jq", q}}
	})
	b := builds(t)
	for f := range strings.FieldsSeq(others) {
		t.Run(f, func(t *testing.T) {
			got, want := lines(runAt(t, b.rust, run(f)).stdout), lines(runAt(t, b.golang, run(f)).stdout)
			if len(got) != len(want) {
				t.Fatalf("%d results, want %d", len(got), len(want))
			}
			for i := range want {
				x, errX := strconv.ParseFloat(strings.Trim(got[i], "[]"), 64)
				y, errY := strconv.ParseFloat(strings.Trim(want[i], "[]"), 64)
				if got[i] != want[i] && (errX != nil || errY != nil || math.Abs(x-y) > 1e-13*math.Abs(y)) {
					t.Errorf("result %d: %s, want %s", i, got[i], want[i])
				}
			}
		})
	}
}

// templates are Go templates run on document.
const templates = `
{{html .nope}}
{{js .nope}}
{{urlquery .nope}}
{{html .nope "a" 1 2}}
{{print .nope}}
{{range 3}}{{.}}{{else}}none{{end}}
{{range 0}}{{.}}{{else}}none{{end}}
{{range -5}}{{.}}{{else}}none{{end}}
{{range index "abc" 0}}{{break}}{{end}}
{{printf "%5v|%-5v|%05d|%+d|% d|%x|%#x|%#o|%O|%b|%c|%q|%U|%#U" .a .a 7 7 7 255 255 8 8 5 65 65 65 65}}
{{printf "%.3d|%8.3d|%08.3d|%.0d|%+.2d" 7 7 7 0 7}}
{{printf "%6.2f|%-8.1f|%08.2f|%+.1e|%g|%.3g|%#g|%G|%x|%b" 2.5 2.5 -2.5 2.5 1e21 1234.5 1.5 1e-7 2.5 2.5}}
{{printf "%s|%10s|%-10s|%.2s|%q|%#q|%+q|%x|% x|%# X" .s "é" "é" "éàü" "a\"b" "ab" "é" "hé" "hé" "hé"}}
{{printf "%v|%#v|%T|%d|%s|%t" .o .o .o .o .a .a}}
{{printf "%[2]d %[1]d|%[3]d|%[x]d|%*d|%-*d|%.*f|%*d" 1 2}}
{{printf "%*d|%.*f|%*d|%!|%z|%" 5 1 2 3.14159 -4 7 9 9}}
{{printf "%999999999d" 1}}
{{printf "%.999999999f|" 1.5}}
{{printf "%d %d" 1}}{{printf "%d" 1 "x" nil}}
{{tablerow .ctl "x"}}{{tablerow "ab" "y"}}
{{.}}
{{.n}} {{.f}} {{.big}} {{.small}} {{.stamp}} {{.neg}}
{{.s}} {{.nul}} {{.t}} {{.nope}} {{.nope.x}} {{.e}}|
{{.nul.x}}
{{.s.x}}
{{.a.x}}
{{.o.c.d}} {{.a}} {{.csv}} {{.o}}
{{$}} {{$.n}}
{{range .items}}{{.id}},{{end}}
{{range .items}}{{.name}}{{else}}none{{end}}
{{range .nope}}x{{else}}none{{end}}
{{range $i, $v := .a}}{{$i}}={{$v}} {{end}}
{{range $k, $v := .o}}{{$k}}={{$v}} {{end}}
{{range $v := .a}}{{$v}}{{end}}
{{range .n}}x{{end}}
{{range 3}}{{.}}{{end}}
{{range $i := 3}}{{$i}}{{end}}
{{range .s}}x{{end}}
{{range .a}}{{if eq . 1.0}}{{continue}}{{end}}{{.}}{{end}}
{{range .a}}{{if eq . 1.0}}{{break}}{{end}}{{.}}{{end}}
{{break}}
{{if .t}}yes{{end}}{{if .nul}}no{{else}}else{{end}}{{if .e}}a{{else if .n}}b{{else}}c{{end}}
{{with .o}}{{.a}}{{end}}{{with .nul}}x{{else}}y{{end}}{{with .nul}}x{{else with .n}}{{.}}{{end}}
{{$x := .n}}{{$x}}{{$x = 5}}{{$x}}
{{$x}}
{{$x := 1}}{{if true}}{{$x = 2}}{{$x := 3}}{{end}}{{$x}}
{{define "a"}}[{{.}}]{{end}}{{template "a" .n}}{{template "a"}}
{{template "b"}}
{{block "c" .n}}<{{.}}>{{end}}
{{define "a"}}{{template "a" .}}{{end}}{{template "a" .n}}
{{define "a"}}{{.x.y}}{{end}}{{template "a" .n}}
{{define "a"}}1{{end}}{{define "a"}}2{{end}}{{template "a"}}
{{len .a}} {{len .s}} {{len .o}}
{{len .n}}
{{len .nul}}
{{.nul | len}}
{{index .a 0}} {{index .o "a"}} {{index .items 0 "id"}} {{index .o "zz"}}
{{index .a 9}}
{{index .a 3}}
{{index .a "x"}}
{{index .a 1.5}}
{{index .o 1}}
{{index .n 1}}
{{index .nul 1}}
{{index .s 0}}
{{slice .a 1}} {{slice .s 0 2}} {{slice .a 1 2}}
{{slice .a 2 1}}
{{slice .a 9}}
{{slice .n 1}}
{{eq .n 1.0}} {{eq .s "x"}} {{ne .n 2.0}} {{lt .n 2.0}} {{le 1 1}} {{gt 2 1}} {{ge "b" "a"}} {{eq .nul nil}}
{{eq .n 1}}
{{eq .a .a}}
{{eq .n}}
{{lt .a .a}}
{{lt true false}}
{{eq .n 2.0 1.0}} {{eq .nul .nope}}
{{and .n .s}} {{or .nul .n}} {{not .n}} {{and}}
{{and .nul .x.y.z}} {{or .n .s.t}}
{{print .n .s 1 2 "a" "b" 3}}
{{println .n "a"}}
{{printf "%s|%5s|%-5s|%q|%v|%d|%t|%T|%%" .s "a" "b" "c" .n 5 true .f}}
{{printf "%.2f %8.3f %-8.1f| %e %g %06.2f %+d %x %X %c %05d" .f .f .f .f .f .f 5 255 255 65 42}}
{{printf "%d" .n}}
{{printf "%s" .n}}
{{printf "%s" .nul}}
{{printf "%d"}}
{{printf "a" 1 "x"}}
{{printf "%z" 1}}
{{printf "%v %v %v" .a .o .csv}}
{{printf "%.0f" .stamp}} {{printf "%*d" 5 1}} {{printf "%q" .a}}
{{printf .n}}
{{html .s}} {{js .s}} {{urlquery .s}} {{.s | html}}
{{"a" | printf "%s-%s" "b"}}
{{.s | printf "%q" | len}}
{{.n | .s}}
{{.s "a"}}
{{.o.a 1}}
{{call .s}}
{{call .nul}}
{{nope}}
{{nope .n}}
{{(index .items 0).id}} {{(.o).a}} {{(.o.c).d}}
{{(.n).x}}
{{nil}}
{{nil.x}}
{{1.x}}
{{"a".x}}
{{true}} {{1}} {{1.5}} {{1e3}} {{0x1F}} {{017}} {{1_000}} {{'a'}} {{-3}} {{+4}} {{.5}} {{"q\n\u00e9"}}
{{99999999999999999999}}
{{1a}}
{{'ab'}}
{{"abc}}
{{/* comment */}}x{{- /* c */ -}} y
{{/* unclosed
{{/* a */ b}}
a {{- .n -}} b {{ .n }} c
{{.n
{{.n}
{{
{{}}
{{end}}
{{else}}
{{if .n}}
{{if .n}}a{{else}}b{{else}}c{{end}}
{{if}}a{{end}}
{{range}}a{{end}}
{{range $a, $b, $c := .a}}{{end}}
{{$a, $b := .a}}
{{range $a, 1 := .a}}{{end}}
{{.n | 1}}
{{.n | "a"}}
{{.n |}}
{{| .n}}
{{(.n}}
{{.n)}}
{{.n,}}
{{.n + 1}}
{{.n.}}
{{.n..x}}
{{$.items.id}}
{{template .n}}
{{template "a" "b" "c"}}
{{define a}}{{end}}
{{define "a"}}
{{len}}
{{len .a .a}}
{{truncate "a" .s}}
{{truncate 5 .s}} {{truncate 3 .wide}} {{truncate 8 .wide}}| {{truncate 5 .nul}}|{{truncate 50 .s}}
{{truncate 5 .n}}
{{truncate -1 .s}} {{truncate -1 .wide}} {{truncate 0 .s}}|
{{join "," .a}} {{join ", " .csv}}
{{join "," .nested}}
{{join "," .s}}
{{join "," .nul}}
{{join .n .a}}
{{pluck "id" .items}} {{pluck "id" .items | join "/"}}
{{pluck "id" .a}}
{{pluck "id" .csv}}
{{join "," (pluck "tags" .items)}}
{{color "red" .s}} {{color "green+b" .n}} {{color "208+u:blue+h" "x"}} {{color "" "x"}} {{color "nope" "x"}} {{color "reset" "x"}}
{{autocolor "red" .s}} {{autocolor "red" .nul}}
{{color "red" .a}}
{{color "red" 5}}
{{hyperlink "http://x" ""}} {{hyperlink "http://x" "y"}}
{{contains "a" .s}} {{hasPrefix "Gr" .s}} {{hasSuffix "x" .s}} {{replace "e" "E" .s}} {{regexMatch "^Gr.*q" .s}} {{regexMatch "(" .s}}
{{regexMatch "[\\w-.]+" .s}} {{regexMatch "[[:]" .s}} {{regexMatch "^[\\s-é]" .s}}
{{range .dates}}{{timefmt "2006-01-02 15:04:05 MST" .}}|{{timefmt "Monday, 2 Jan 06 3:04PM -0700 Z07:00 __2 002 _2 .000 pm" .}}|{{end}}
{{timefmt "Jan _2 January Janet 01/1 5.999 05 Z0700 -07 2006" (index .dates 0)}}
{{range .dates}}{{timeago . | len | print | len}}{{end}}
{{timeago "2000-01-01T00:00:00Z" | hasSuffix "years ago"}} {{timeago "2999-01-01T00:00:00Z"}}
{{timeago .s}}
{{timeago "2026-13-01T00:00:00Z"}}
{{timeago "2026-02-30T00:00:00Z"}}
{{timeago "2026-02-03T00:00:00"}}
{{timeago "2026-02-03T00:00:00Zx"}}
{{timeago "2026-02-03"}}
{{timeago .n}}
{{timeago .nul}}
{{range .items}}{{tablerow .id .name .v}}{{end}}{{tablerender}}after
{{range .items}}{{tablerow .id .name .v}}{{end}}after
{{tablerow "a" "b"}}{{tablerender}}{{tablerow "long one" "x"}}
{{tablerow .s .wide .s .s .s .s}}{{tablerow "a" "b"}}
{{tablerow .a}}
{{tablerow}}{{tablerow "x\ny" "z"}}
{{tablerow (color "red" "abc") "x"}}{{tablerow "abcdef" "y"}}
{{if and (eq .n 1.0) (or .nul .t)}}ok{{end}}
{{with $x := .n}}{{$x}}{{end}}{{$x}}
{{range $i, $e := .items}}{{if $i}}, {{end}}{{$e.id}}{{end}}
{{range .items}}{{$.n}}{{.tags}}{{len .tags}} {{end}}
{{ .items | len }} {{ len (index .items 0) }}
`

// TestParityTemplates runs every template.
func TestParityTemplates(t *testing.T) {
	t.Parallel()
	url := docServer(t, map[string]string{"/api/doc": document})
	list := append(lines(templates), "a\n{{- .n }}\n{{ .n -}}\n b", "x\n\n  {{.s.y}}", "a\n{{if .n}}\n{{nope}}", "{{.n\n\n", "{{range .a}}{{.}}\n{{end}}")
	run := func(tmpl string) invocation {
		return invocation{url: url, args: []string{"api", "/doc?fields=x", "--template", strings.ReplaceAll(tmpl, "\\N", "\n")}}
	}
	same(t, list, run)
	colored := []string{`{{autocolor "red" .s}}`, `{{.o}}`, `{{range .items}}{{tablerow (autocolor "green" .id) (truncate 30 .name)}}{{end}}`}
	same(t, colored, func(tmpl string) invocation {
		in := run(tmpl)
		in.env = []string{"CLICOLOR_FORCE=1"}
		return in
	})
}

// TestParityColor covers colored JSON, whole and filtered.
func TestParityColor(t *testing.T) {
	t.Parallel()
	url := docServer(t, map[string]string{"/api/doc": document, "/api/two": "{} [] [{}]", "/api/empty": "", "/api/bad": `nope`})
	color := []string{"CLICOLOR_FORCE=1"}
	list := []string{".", ".o", ".n", ".s", ".a", "[]", "{}", "[[],{}]", ".csv", "5", "[.html]", "nope"}
	same(t, list, func(q string) invocation {
		return invocation{url: url, env: color, args: []string{"api", "/doc?fields=x", "--jq", q}}
	})
	same(t, []string{"/doc?fields=x", "/two", "/empty", "/bad"}, func(path string) invocation {
		return invocation{url: url, env: color, args: []string{"api", path}}
	})
}

// TestParityWidth lays out tables for a terminal: one that GH_FORCE_TTY makes
// up, and a real one of 130 columns whose output goes to a pipe.
func TestParityWidth(t *testing.T) {
	t.Parallel()
	word := strings.Repeat("wide ", 20)
	url := docServer(t, map[string]string{"/api/doc": `{"s":"` + word + `"}`})
	template := `{{tablerow .s .s}}{{tablerow "a" "b"}}`
	for _, spec := range []string{"130", "60", "50%", "0", "-5", "x", "0%"} {
		same(t, []string{"GH_FORCE_TTY=" + spec}, func(line string) invocation {
			return invocation{url: url, env: []string{line}, args: []string{"api", "/doc?fields=s", "--template", template}}
		})
	}
	script, err := exec.LookPath("script")
	if err != nil || runtime.GOOS != "linux" {
		t.Skip("needs util-linux's script")
	}
	b := builds(t)
	piped := func(bin string) outcome {
		line := "stty rows 40 cols 130; '" + bin + "' api '/doc?fields=s' --template '" + template + "' | cat"
		return runAt(t, script, invocation{url: url, env: []string{"TERM=xterm", "SHELL=/bin/sh"}, args: []string{"-qec", line, "/dev/null"}})
	}
	want := piped(b.golang)
	if first := strings.TrimRight(lines(want.stdout)[0], "\r"); len(first) < 100 {
		t.Fatalf("the Go build did not see the terminal: %q", first)
	}
	compare(t, piped(b.rust), want)
}

// TestParityDocuments feeds documents that are not, or barely, JSON.
func TestParityDocuments(t *testing.T) {
	t.Parallel()
	docs := []string{
		"<html>", "", "  ", `{"a":1`, "[1,2", `{"a" 1}`, "{a:1}", "[1,]", `{"a":1,}`, `{"a":tru}`, "nul", "01", "1.", "-", "1e", `"abc`,
		`"a\x"`, `"a\u12"`, "\"\t\"", "{} x", "[1 2]", `"\ud800"`, `"\ud83d\ude00"`, `{"a":1,"a":2}`, "1e400", "[1e400]", `{"a":{"b":}}`,
		"\x80", "\"\x80\xff\"", "trux", "[1,2]]", "-0", "1E5", "{'a':1}", `{"a":1,2}`, "\"<>&\u2028\"", "null", "[]", `{"é`, "{\"a\":1}\n\n",
		`{"a":1e400}`, `{"a":[1e400]}`, "é", `"a" é`, `[é]`, "\"a\x01b\"", `"\uD800x"`, `"\uD800\u0041"`, `{"a":1 "b"}`, `[1 é]`, "-x", "1ex", "1.x", "tRue", "\x01",
	}
	served, list := map[string]string{}, []string{}
	for i, d := range docs {
		path := "/doc" + strconv.Itoa(i)
		served["/api"+path] = d
		list = append(list, path)
	}
	url := docServer(t, served)
	for _, extra := range [][]string{{"--jq", "."}, {"--template", "{{.}}"}, {"--paginate"}, {}} {
		same(t, list, func(path string) invocation {
			return invocation{url: url, args: append([]string{"api", path + "?fields=x"}, extra...)}
		})
	}
}

// received is what a server saw of one request, without the headers that
// differ in every run.
func received(r *http.Request) string {
	body, _ := io.ReadAll(r.Body)
	h := r.Header.Clone()
	h.Del("User-Agent")
	h.Del("Content-Length")
	var b strings.Builder
	fmt.Fprintf(&b, "%s %s host=%s length=%d body=%q\n", r.Method, r.RequestURI, r.Host, r.ContentLength, body)
	_ = h.Write(&b)
	return b.String()
}

// recorder keeps what a build sent.
type recorder struct {
	mu  sync.Mutex
	got []string
}

func (r *recorder) add(s string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.got = append(r.got, s)
}

func (r *recorder) take() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	got := r.got
	r.got = nil
	return got
}

// each runs one case with both builds, one after the other, and compares their
// output and what the server received.
func each(t *testing.T, name string, rec *recorder, in invocation) {
	t.Helper()
	b := builds(t)
	t.Run(name, func(t *testing.T) {
		run := func(bin string) outcome {
			rec.take()
			o := runAt(t, bin, in)
			for _, r := range rec.take() {
				o.requests = append(o.requests, strings.ReplaceAll(r, strings.TrimPrefix(in.url, "http://"), "fake"))
			}
			return o
		}
		want := run(b.golang)
		compare(t, run(b.rust), want)
	})
}

// requestMux answers the paths TestParityRequests asks for, under /youtrack.
func requestMux(elsewhere string) *http.ServeMux {
	mux := http.NewServeMux()
	handle := func(path string, h http.HandlerFunc) { mux.HandleFunc("/youtrack/api/"+path, h) }
	for path, to := range map[string]struct {
		code     int
		location string
	}{
		"found":    {302, "/youtrack/api/end?x=1"},
		"relative": {301, "end"},
		"dots":     {301, "../api/./end"},
		"see":      {303, "/youtrack/api/end"},
		"keep":     {307, "/youtrack/api/end"},
		"keep8":    {308, "/youtrack/api/end"},
		"loop":     {302, "/youtrack/api/loop"},
		"outside":  {302, "/other/api/end?token=1"},
		"away":     {302, elsewhere + "/youtrack/api/end"},
		"away7":    {307, elsewhere + "/youtrack/api/end"},
		"nowhere":  {302, ""},
	} {
		handle(path, func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Location", to.location)
			w.WriteHeader(to.code)
		})
	}
	handle("end", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"end":true}`)
	})
	handle("gzip", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		if !strings.Contains(r.Header.Get("Accept-Encoding"), "gzip") {
			_, _ = io.WriteString(w, `{"plain":true}`)
			return
		}
		w.Header().Set("Content-Encoding", "gzip")
		z := gzip.NewWriter(w)
		_, _ = io.WriteString(z, `{"zipped":true}`)
		_ = z.Close()
	})
	handle("headers", func(w http.ResponseWriter, _ *http.Request) {
		h := w.Header()
		h["x-lower-case"] = []string{"a"}
		h["X-Two"] = []string{"1", "2"}
		h.Set("ETag", `"x"`)
		h.Set("Content-Type", "application/vnd.x+json; charset=utf-8")
		w.WriteHeader(http.StatusNonAuthoritativeInfo)
		_, _ = io.WriteString(w, "{}")
	})
	handle("chunked", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = io.WriteString(w, "one ")
		w.(http.Flusher).Flush()
		_, _ = io.WriteString(w, "two")
	})
	handle("status/{code}", func(w http.ResponseWriter, r *http.Request) {
		code, _ := strconv.Atoi(r.PathValue("code"))
		w.Header().Set("Retry-After", "0")
		w.WriteHeader(code)
		_, _ = io.WriteString(w, r.URL.Query().Get("body"))
	})
	tries := 0
	handle("flaky", func(w http.ResponseWriter, _ *http.Request) {
		if tries++; tries%3 != 0 {
			w.Header().Set("Retry-After", "0")
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		_, _ = io.WriteString(w, "at last")
	})
	handle("later", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Retry-After", "3600")
		w.WriteHeader(http.StatusTooManyRequests)
	})
	handle("drop", func(http.ResponseWriter, *http.Request) { panic(http.ErrAbortHandler) })
	handle("slow", func(_ http.ResponseWriter, r *http.Request) { <-r.Context().Done() })
	partial := func(w http.ResponseWriter) {
		w.Header().Set("Content-Length", "100")
		_, _ = io.WriteString(w, "part")
		w.(http.Flusher).Flush()
	}
	handle("stall", func(w http.ResponseWriter, r *http.Request) {
		partial(w)
		<-r.Context().Done()
	})
	handle("cut", func(w http.ResponseWriter, _ *http.Request) { partial(w) })
	handle("pages", func(w http.ResponseWriter, r *http.Request) {
		// Caps $top at 2 and has 5 items.
		skip, _ := strconv.Atoi(r.URL.Query().Get("$skip"))
		items := []string{`{"a": "<x>"}`, ` 1.50`, "\"\\u00e9 \u2028\"", "[ ]", "null"}
		_, _ = io.WriteString(w, "[ "+strings.Join(items[min(skip, 5):min(skip+2, 5)], " , ")+" ]")
	})
	return mux
}

// TestParityRequests compares whole requests, redirects, retries and headers.
func TestParityRequests(t *testing.T) {
	t.Parallel()
	rec := &recorder{}
	other := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		rec.add("ELSEWHERE " + received(r))
	}))
	defer other.Close()
	mux := requestMux(other.URL)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(received(r))
		w.Header().Set("Date", "Thu, 24 Dec 2026 00:00:00 GMT")
		mux.ServeHTTP(w, r)
	}))
	defer srv.Close()
	url := srv.URL + "/youtrack"
	for _, line := range []string{
		"found", "relative", "dots", "see -f a=1", "keep -f a=1", "keep8 -X PUT -f a=1", "found -X DELETE", "found -X HEAD", "loop", "outside", "away", "away7 -f a=1", "nowhere",
		"found -H Cookie:a=b -H Referer:me -H X-Own:1", "see --input - -H Content-Type:text/x",
		"gzip", "gzip -i", "gzip -H Accept-Encoding:gzip", "gzip -H Range:bytes=0-", "gzip -X HEAD -i", "headers -i", "headers --jq .", "chunked -i",
		"end -H Accept:text/html -H Authorization:mine -H User-Agent:me -H x-two:1 -H X-Two:2", "end -X GET --input -", "end -X DELETE --input -", "end -X POST", "end -X OPTIONS", "end -X PROPFIND", "end -X put --input -",
		"status/204 -i", "status/404 -i", "status/500", "status/500 -X POST", "status/502", "status/429 -f a=1", `status/418?body={"error":"tea"}`, `status/400?body={"error":"a","error_description":"b"}`, `status/400?body={"error_description":"b"}`, "status/401", "status/304", "flaky", "later",
		"drop", "drop -X POST", "cut", "cut -i", "cut --jq .",
		"pages --paginate", "pages --paginate -i --jq length", "pages?$skip=3 --paginate", url + "/api/end", "HTTP" + url[4:] + "/api/end?x=1", srv.URL + "/api/end", url + "x/api/end",
	} {
		args := append([]string{"api"}, strings.Fields(line)...)
		// The proxy is not used for loopback; nothing listens there.
		each(t, strings.ReplaceAll(line, srv.URL, ""), rec, invocation{url: url, args: args, stdin: `{"in":1}`, env: []string{"HTTP_PROXY=http://127.0.0.1:9"}})
	}
	for _, line := range []string{"slow", "slow -X POST", "stall", "stall --paginate"} {
		each(t, "timeout "+line, rec, invocation{url: url, args: append([]string{"api"}, strings.Fields(line)...), env: []string{"YTRACK_TIMEOUT=700ms"}})
	}
	each(t, "refused", rec, invocation{url: "http://127.0.0.1:9", args: []string{"api", "/x"}})
}

// TestParityIPv6 connects to a server on the IPv6 loopback address.
func TestParityIPv6(t *testing.T) {
	t.Parallel()
	l, err := net.Listen("tcp", "[::1]:0")
	if err != nil {
		t.Skip("no IPv6 here")
	}
	rec := &recorder{}
	srv := httptest.NewUnstartedServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) { rec.add(received(r)) }))
	_ = srv.Listener.Close()
	srv.Listener = l
	srv.Start()
	defer srv.Close()
	each(t, "ipv6", rec, invocation{url: srv.URL, env: []string{"HTTP_PROXY=http://127.0.0.1:9"}, args: []string{"api", "/x", "-i"}})
}

// TestParityProxy sends requests for a host that does not exist through a
// proxy on loopback.
func TestParityProxy(t *testing.T) {
	t.Parallel()
	rec := &recorder{}
	proxy := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(received(r))
		if r.Method == http.MethodConnect {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		_, _ = io.WriteString(w, "by proxy")
	}))
	defer proxy.Close()
	address := strings.TrimPrefix(proxy.URL, "http://")
	plain, secure := "http://youtrack.invalid/yt", "https://youtrack.invalid"
	for _, c := range []struct {
		name, url string
		env       []string
	}{
		{"http", plain, []string{"HTTP_PROXY=" + proxy.URL}},
		{"lower case, without a scheme", plain, []string{"http_proxy=" + address}},
		{"with a login", plain, []string{"HTTP_PROXY=http://user:p%40ss@" + address}},
		{"https", secure, []string{"HTTPS_PROXY=" + proxy.URL}},
		{"https with a login", secure, []string{"HTTPS_PROXY=http://user:pw@" + address}},
		{"no proxy, other host", plain, []string{"HTTP_PROXY=" + proxy.URL, "NO_PROXY=example.com,.youtrack.invalid,10.0.0.0/8,youtrack.invalid:81"}},
		{"proxy down", plain, []string{"HTTP_PROXY=http://127.0.0.1:9"}},
		{"CGI", plain, []string{"HTTP_PROXY=" + proxy.URL, "REQUEST_METHOD=GET"}},
	} {
		each(t, c.name, rec, invocation{url: c.url, env: c.env, args: []string{"api", "/x?a=1"}})
	}
}

// certificate describes a server's own certificate.
type certificate struct {
	name     string
	ca       bool
	from, to time.Duration
	names    []string
	ips      []net.IP
	usage    []x509.ExtKeyUsage
}

// own makes a certificate signed by its own key, and its PEM.
func (c certificate) own(t *testing.T) (tls.Certificate, []byte) {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	usage := x509.KeyUsageDigitalSignature
	if c.ca {
		usage |= x509.KeyUsageCertSign
	}
	form := &x509.Certificate{
		SerialNumber: big.NewInt(7), Subject: pkix.Name{CommonName: "own " + c.name},
		NotBefore: time.Now().Add(c.from).UTC().Truncate(time.Second), NotAfter: time.Now().Add(c.to).UTC().Truncate(time.Second),
		IsCA: c.ca, BasicConstraintsValid: true, KeyUsage: usage, ExtKeyUsage: c.usage, DNSNames: c.names, IPAddresses: c.ips,
	}
	der, err := x509.CreateCertificate(rand.Reader, form, form, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	return tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key}, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
}

// TestParityTLS connects to servers whose certificate is their own, trusted by
// SSL_CERT_FILE or not. The time in an expiry error differs in every run.
func TestParityTLS(t *testing.T) {
	t.Parallel()
	b := builds(t)
	loopback := []net.IP{net.IPv4(127, 0, 0, 1)}
	server := []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth}
	hour := time.Hour
	good := certificate{ca: true, from: -hour, to: hour, ips: loopback, usage: server}
	_, other := certificate{name: "other", ca: true, from: -hour, to: hour}.own(t)
	now := regexp.MustCompile(`current time \S+`)
	for _, c := range []struct {
		name    string
		cert    certificate
		version uint16
		trusted bool
		refused bool
	}{
		{"a trusted CA", good, tls.VersionTLS13, true, false},
		{"a trusted CA over TLS 1.2", good, tls.VersionTLS12, true, false},
		{"a trusted CA without a usage", certificate{ca: true, from: -hour, to: hour, ips: loopback}, 0, true, false},
		{"a CA that is not trusted", good, 0, false, true},
		{"a trusted CA for another address", certificate{ca: true, from: -hour, to: hour, ips: []net.IP{net.IPv4(10, 0, 0, 1)}, usage: server}, 0, true, true},
		{"a trusted CA for a name", certificate{ca: true, from: -hour, to: hour, names: []string{"example.com"}, usage: server}, 0, true, true},
		{"an expired trusted CA", certificate{ca: true, from: -2 * hour, to: -hour, ips: loopback, usage: server}, 0, true, true},
		{"a trusted CA of tomorrow", certificate{ca: true, from: hour, to: 2 * hour, ips: loopback, usage: server}, 0, true, true},
		{"a trusted CA for clients", certificate{ca: true, from: -hour, to: hour, ips: loopback, usage: []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}}, 0, true, true},
		{"not a CA, not trusted", certificate{from: -hour, to: hour, ips: loopback, usage: server}, 0, false, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			cert, text := c.cert.own(t)
			if !c.trusted {
				text = other
			}
			store := filepath.Join(t.TempDir(), "store.pem")
			if err := os.WriteFile(store, text, 0o600); err != nil {
				t.Fatal(err)
			}
			var asked atomic.Int64
			srv := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				asked.Add(1)
				_, _ = io.WriteString(w, "secure")
			}))
			srv.Config.ErrorLog = log.New(io.Discard, "", 0)
			srv.TLS = &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12, MaxVersion: c.version}
			srv.StartTLS()
			defer srv.Close()
			in := invocation{url: srv.URL, env: []string{"SSL_CERT_FILE=" + store, "SSL_CERT_DIR=" + t.TempDir()}, args: []string{"api", "/x"}}
			run := func(bin string) outcome {
				o := runAt(t, bin, in)
				o.stderr = now.ReplaceAllString(o.stderr, "current time X")
				return o
			}
			want := run(b.golang)
			asked.Store(0)
			got := run(b.rust)
			compare(t, got, want)
			if refused := got.code != 0; refused != c.refused || (refused && asked.Load() > 0) {
				t.Errorf("refused %v, want %v; %d requests; Go says: %s", refused, c.refused, asked.Load(), want.stderr)
			}
		})
	}
}

// TestParityDebug compares the --debug log, whose times differ in every run.
func TestParityDebug(t *testing.T) {
	t.Parallel()
	b := builds(t)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Date", "Thu, 24 Dec 2026 00:00:00 GMT")
		w.Header().Set("Set-Cookie", "a=b; Path=/")
		w.Header().Set("X-Leak", fakeToken)
		if r.URL.Path == "/api/found" {
			http.Redirect(w, r, "/api/end", http.StatusFound)
		}
	}))
	defer srv.Close()
	mask := func(o outcome) outcome {
		text := strings.Split(o.stderr, "\n")
		for i, l := range text {
			if strings.HasPrefix(l, "* Request at ") {
				text[i] = "* Request at"
			}
			if at := strings.LastIndex(l, " ("); strings.HasPrefix(l, "< HTTP/") && at > 0 {
				text[i] = l[:at]
			}
		}
		o.stderr = strings.Join(text, "\n")
		return o
	}
	in := invocation{url: srv.URL, args: []string{"api", "/found", "--debug", "-H", "Cookie: secret", "-H", "x-a: 1", "-f", "a=1"}}
	got := mask(runAt(t, b.rust, in))
	compare(t, got, mask(runAt(t, b.golang, in)))
	if strings.Contains(got.stderr, fakeToken) {
		t.Error("the token is in the log")
	}
}
