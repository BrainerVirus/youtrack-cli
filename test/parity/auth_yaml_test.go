package parity

import (
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"strings"
	"testing"

	"gopkg.in/yaml.v3"
)

// yamlHosts is hosts.yml as a third party reads it.
type yamlHosts struct {
	Hosts map[string]yamlHost `yaml:"hosts"`
}

type yamlHost struct {
	User  string   `yaml:"user"`
	Paths []string `yaml:"paths"`
}

// goReads tells whether yaml.v3 reads s back from what it writes itself. It
// does not for some strings that start with a line break.
func goReads(s string) bool {
	in := yamlHosts{Hosts: map[string]yamlHost{"a": {User: s, Paths: []string{s, "/" + s}}, "b": {User: "x", Paths: []string{"x"}}}}
	text, err := yaml.Marshal(in)
	if err != nil {
		return false
	}
	var out yamlHosts
	return yaml.Unmarshal(text, &out) == nil && reflect.DeepEqual(in, out)
}

// yamlAtoms are what the generated strings are made of: YAML's own characters,
// words it gives a meaning, control characters and the ends of Unicode's
// ranges.
var yamlAtoms = strings.Split("a|Z|0|1|9| |  |-|?|:|: | #|#|\"|'|\\|{|}|[|]|,|&|*|!|>|%|@|`|~|null|Null|true|True|yes|YES|on|Off|y|N|<<|.|_|+|=|/|"+
	"0x|0X1f|0o7|0b1|1e3|1.5|.5|.inf|-.INF|.nan|---|...|- |2024-01-02|2024-1-2T1:2:3Z|12:30|1_000|007|é|ñ|\t|\r|\x00|\x07|\x1b|\x7f|\u0080|\u0085|\u009f|\u00a0|"+
	"\ud7ff|\ue000|\ufdd0|\ufeff|\ufffd|\ufffe|\uffff|\U00010000|\U0001f600|\U0001ffff|\U0010ffff", "|")

var datelike = regexp.MustCompile(`^ +(user:|-) '?[0-9]{4}-`)

// yamlStrings are strings for the writer: every character of the ranges that
// matter in four positions, and random mixes. With breaks they also hold the
// line breaks that yaml.v3 writes as a block or between single quotes, which
// Rust writes escaped.
func yamlStrings(breaks bool) []string {
	var out []string
	add := func(from, to rune) {
		for c := from; c <= to; c++ {
			if c >= 0xd800 && c <= 0xdfff || !breaks && strings.ContainsRune("|\n\u2028\u2029", c) {
				continue
			}
			s := string(c)
			out = append(out, s, "a"+s, s+"a", "a"+s+"b")
		}
	}
	add(0, 0x17f)
	add(0x1ff0, 0x2070)
	add(0xd7f0, 0xe00f)
	add(0xfdc8, 0xfdf8)
	add(0xfef0, 0xff0f)
	add(0xfff0, 0x1000f)
	add(0x1fffe, 0x1ffff)
	add(0x10fffe, 0x10ffff)
	atoms := append([]string{"|"}, yamlAtoms...)
	if breaks {
		atoms = append(atoms, "\n", "\n", "\n ", " \n", "\u2028", "\u2029")
	}
	r := rand.New(rand.NewPCG(1, 2))
	for range 6000 {
		var s strings.Builder
		for range 1 + r.IntN(6) {
			s.WriteString(atoms[r.IntN(len(atoms))])
		}
		out = append(out, s.String())
	}
	return out
}

// TestAuthYAML makes both builds rewrite a hosts.yml full of generated logins
// and paths. Each must be able to read what the other wrote.
func TestAuthYAML(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	a, b := twoServers(t)
	for name, bin := range ports {
		for _, breaks := range []bool{false, true} {
			t.Run(fmt.Sprintf("%s/line breaks %t", name, breaks), func(t *testing.T) {
				t.Parallel()
				want := yamlStrings(breaks)
				var text, readable strings.Builder
				text.WriteString("hosts:\n")
				readable.WriteString("hosts:\n")
				skipped := map[int]bool{}
				for i, s := range want {
					var q strings.Builder
					for _, c := range s {
						fmt.Fprintf(&q, `\U%08X`, c)
					}
					line := fmt.Sprintf("  h%05d: {url: \"https://h\", user: \"%s\", paths: [\"%s\", \"/%s\"]}\n", i, q.String(), q.String(), q.String())
					text.WriteString(line)
					if skipped[i] = breaks && !goReads(s); !skipped[i] {
						readable.WriteString(line)
					}
				}
				lost := 0
				for _, s := range skipped {
					if s {
						lost++
					}
				}
				if lost > len(want)/10 {
					t.Fatalf("yaml.v3 does not read %d of %d strings", lost, len(want))
				}
				rewrite := func(bin, text string) string {
					e := newAuthEnv(t, a, b, "unix:path=/nonexistent/bus")
					file := filepath.Join(e.config(), "hosts.yml")
					if err := os.MkdirAll(e.config(), 0o700); err != nil {
						t.Fatal(err)
					}
					if err := os.WriteFile(file, []byte(text), 0o600); err != nil {
						t.Fatal(err)
					}
					if o := e.run(t, bin, ytrack("auth", "switch", "--host", "h00000")); o.code != 0 {
						t.Fatalf("%s: exit %d\n%s", bin, o.code, clip(o.stderr))
					}
					out, err := os.ReadFile(file)
					if err != nil {
						t.Fatal(err)
					}
					return string(out)
				}
				load := func(text string) yamlHosts {
					var h yamlHosts
					if err := yaml.Unmarshal([]byte(text), &h); err != nil {
						t.Fatal(err)
					}
					return h
				}
				ours := rewrite(bin, text.String())
				got := load(ours)
				theirs := rewrite(goBin, readable.String())
				back := load(rewrite(bin, theirs))
				bad := 0
				for i, s := range want {
					key := fmt.Sprintf("h%05d", i)
					same := func(h yamlHosts) bool {
						e := h.Hosts[key]
						return e.User == s && len(e.Paths) == 2 && e.Paths[0] == s && e.Paths[1] == "/"+s
					}
					if !same(got) {
						bad++
						t.Errorf("%q written by %s reads as %+q", s, name, got.Hosts[key])
					}
					if !skipped[i] && !same(back) {
						bad++
						t.Errorf("%q written by Go reads as %+q in %s", s, back.Hosts[key], name)
					}
					if bad > 20 {
						t.Fatal("and more")
					}
				}
				if breaks {
					return
				}
				g, w := strings.Split(ours, "\n"), strings.Split(theirs, "\n")
				for i := range min(len(g), len(w)) {
					// Rust quotes everything that starts like a date.
					if g[i] != w[i] && !datelike.MatchString(w[i]) {
						if bad++; bad > 20 {
							t.Fatal("and more")
						}
						t.Errorf("line %d:\n%q\nwant:\n%q", i+1, g[i], w[i])
					}
				}
				if len(g) != len(w) {
					t.Errorf("%d lines, want %d", len(g), len(w))
				}
			})
		}
	}
}

// handEdited are hosts.yml files people write by hand, which each build must
// read, and rewrite, alike. {A} is a server's key.
var handEdited = map[string]string{
	"merge": `x: &x {url: "http://{A}", user: merged, storage: file}
default_host: "{A}"
hosts:
  "{A}": {<<: *x, storage: keyring}
`,
	"merge a list": `x: &x {url: "http://{A}", auth: first}
y: &y {auth: second, user: 1.50, paths: [/y]}
default_host: "{A}"
hosts:
  "{A}":
    <<: [*x, *y]
`,
	"merge into hosts": `all: &all
  "{A}": {url: "http://{A}", user: anna}
default_host: "{A}"
hosts:
  <<: *all
  b.example: {url: https://b.example}
`,
	"merge nested": `x: &x {url: "http://{A}", user: deep}
y: &y {<<: *x, auth: token}
default_host: "{A}"
hosts:
  "{A}": {<<: *y, user: ~}
`,
	"aliases": `x: &x http://{A}
n: &n 007
p: &p [/a, ~, "/b"]
default_host: "{A}"
hosts:
  "{A}": {url: *x, user: *n, paths: *p}
`,
	"numbers":            "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", user: 1.50, auth: 0x1F, storage: 007, paths: [+12, 1e3, TRUE, 123456789012345678901234567890]}\n",
	"a quoted <<":        "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", \"<<\": {user: no}}\n",
	"tags":               "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", user: !!str 12, auth: !x y, storage: !!float 1.50}\n",
	"fields of tomorrow": "default_host: \"{A}\"\nnew: {[a]: [1]}\nhosts:\n  \"{A}\": {url: \"http://{A}\", new: [{a: 1}]}\n",
}

// refused are files Go does not load. Neither build may write over them.
var refused = map[string]string{
	"merge a scalar":  "hosts:\n  \"{A}\": {url: \"http://{A}\", <<: 1}\n",
	"merge a list":    "hosts:\n  \"{A}\": {url: \"http://{A}\", <<: [1]}\n",
	"url is a list":   "hosts:\n  \"{A}\": {url: [\"http://{A}\"], user: anna}\n",
	"paths is a text": "hosts:\n  \"{A}\": {url: \"http://{A}\", paths: /a}\n",
	"hosts is a list": "hosts: [\"{A}\"]\n",
	"a list":          "- a\n",
}

// TestAuthHandEdited runs both builds over handEdited and refused.
func TestAuthHandEdited(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	steps := []step{
		ytrack("auth", "status", "--json", "host,url,storage,paths,state"),
		ytrack("auth", "paths", "add", "/zz/**", "--host", "{A}"),
		ytrack("auth", "status"),
	}
	for name, bin := range ports {
		for file, text := range handEdited {
			t.Run(name+"/"+file, func(t *testing.T) {
				compareFlow(t, goBin, bin, "unix:path=/nonexistent/bus", map[string]string{"hosts.yml": text, "credentials.yml": "\"{A}\": {TOKEN}\n"}, steps)
			})
		}
		for file, text := range refused {
			t.Run(name+"/refused/"+file, func(t *testing.T) {
				refuse := make([]step, len(steps))
				for i, s := range steps {
					// Each build has its own words for what is wrong.
					refuse[i] = s.anyStderr()
				}
				compareFlow(t, goBin, bin, "unix:path=/nonexistent/bus", map[string]string{"hosts.yml": text}, refuse)
			})
		}
	}
}

// TestAuthHostEscapes logs in at service URLs with percent escapes. The key
// names the keyring entry, so another key would log the user out.
func TestAuthHostEscapes(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	var steps []step
	for _, path := range []string{
		"/a%20b", "/%41b/api", "/%C3%A9", "/a%2Fb", "/x%2F", "/%2541", "/a%3Fb", "/a%23b", "/a+b", "/a%7Eb%2e", "/é", "/a b",
		"/%zz", "/%4", "/%", "/ok#%zz", "/ok?%zz",
	} {
		host := "http://{A}" + path
		steps = append(steps,
			ytrack("auth", "status", "--json", "host,url", "--host", host).with("YTRACK_TOKEN=perm-env"),
			ytrack("auth", "logout", "--host", host).with("YTRACK_TOKEN=perm-env"),
		)
	}
	for _, host := range []string{"http://%6cocalhost", "http://a%C3%A9.invalid", "http://a%25.invalid", "http://a%zz", "ftp://a/%zz", "http://{A}:%zz"} {
		steps = append(steps, ytrack("auth", "logout", "--host", host))
	}
	files := map[string]string{"hosts.yml": `hosts:
  "{A}/a b": {url: "http://{A}/a b"}
  "{A}/Ab": {url: "http://{A}/Ab"}
  "{A}/é": {url: "http://{A}/é"}
  "{A}/%41": {url: "http://{A}/%41"}
`, "credentials.yml": `"{A}/a b": perm-wrong
"{A}/Ab": perm-wrong
"{A}/é": perm-wrong
"{A}/%41": perm-wrong
`}
	for name, bin := range ports {
		t.Run(name, func(t *testing.T) {
			compareFlow(t, goBin, bin, "unix:path=/nonexistent/bus", files, steps)
		})
	}
}
