package parity

import (
	"bytes"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// oddYouTrack is a fake YouTrack behind a proxy that replaces text in its
// answers and, with cut, breaks off the answer to a DELETE it carried out.
func oddYouTrack(t *testing.T, cut bool, replace ...string) (*cmdtest.FakeYouTrack, string) {
	t.Helper()
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	yt.SeedSampleProjects()
	yt.SeedSampleWorkItems()
	to, err := url.Parse(yt.URL())
	if err != nil {
		t.Fatal(err)
	}
	proxy := httputil.NewSingleHostReverseProxy(to)
	proxy.ModifyResponse = func(r *http.Response) error {
		text, err := io.ReadAll(r.Body)
		if err != nil {
			return err
		}
		text = []byte(strings.NewReplacer(replace...).Replace(string(text)))
		r.Body = io.NopCloser(bytes.NewReader(text))
		r.ContentLength = int64(len(text))
		r.Header.Set("Content-Length", strconv.Itoa(len(text)))
		return nil
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !cut || r.Method != http.MethodDelete {
			// The answer must be plain for the replacement.
			r.Header.Del("Accept-Encoding")
			proxy.ServeHTTP(w, r)
			return
		}
		inner := &discard{header: http.Header{}}
		proxy.ServeHTTP(inner, r)
		w.Header().Set("Content-Length", "50")
		w.WriteHeader(http.StatusOK)
		_, _ = io.WriteString(w, "{")
		w.(http.Flusher).Flush()
		panic(http.ErrAbortHandler)
	}))
	t.Cleanup(srv.Close)
	return yt, srv.URL
}

type discard struct{ header http.Header }

func (d *discard) Header() http.Header         { return d.header }
func (d *discard) Write(p []byte) (int, error) { return len(p), nil }
func (d *discard) WriteHeader(int)             {}

// TestParityOddAnswers gives both builds answers with names in letters that
// Unicode folds in groups, a negative count, and a DELETE that breaks off.
func TestParityOddAnswers(t *testing.T) {
	t.Parallel()
	b := builds(t)
	for _, c := range []struct {
		name    string
		args    []string
		cut     bool
		replace []string
		want    string // in Go's output
		code    int
	}{
		{name: "a tag in another case", args: []string{"tag", "create", "οδοσ"}, replace: []string{"backend", "ΟΔΟΣ"}, want: "already exists", code: 1},
		{name: "a work type in another case", args: []string{"work-item", "add", "NSR-40", "--duration", "1h", "--date", "2026-01-02", "--type", "οδοσ"}, replace: []string{"Development", "ΟΔΟΣ"}},
		{name: "a negative count in a view", args: []string{"issue", "view", "NSR-40", "--comments"}, replace: []string{`"commentsCount":`, `"commentsCount":-1,"was":`}},
		{name: "a deletion whose answer breaks off", args: []string{"work-item", "delete", "NSR-40", "115-1", "--yes"}, cut: true},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			run := func(bin string) outcome {
				yt, at := oddYouTrack(t, c.cut, c.replace...)
				o := runAt(t, bin, invocation{url: at, args: c.args, env: []string{"YTRACK_TOKEN=" + yt.Token}})
				for _, r := range yt.Requests() {
					o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s", r.Method, r.Path, r.RawQuery, r.Body))
				}
				return o
			}
			want := run(b.golang)
			if want.code != c.code || !strings.Contains(want.stdout+want.stderr, c.want) {
				t.Fatalf("Go: exit %d\n%s%s", want.code, want.stdout, want.stderr)
			}
			compare(t, run(b.rust), want)
		})
	}
}

// TestParityFold matches every pair of these letters and classes in any case.
func TestParityFold(t *testing.T) {
	t.Parallel()
	const text = `"kKKsSſσςΣßẞİıiIǅǄǆµμΜᾳᾼᾀᾈβϐé5ⓐⅣªˣ٣ा𐌀 _"`
	var list []string
	for _, class := range []string{`[^a-z]`, `[a-z]`, `\\w`, `\\W`, `[^\\w]`, `[^\\W]`, `\\p{Lu}`, `\\P{Lu}`, `[^\\P{Lu}]`, `\\p{Ll}`, `[^\\p{Ll}]`, `[[:^alpha:]]`, `[[:upper:]]`, `[Α-Ω]`, `[^σ]`, "ς", "ǅ", "ß", "i", "K", "ᾼ", `\\p{Lt}`, `\\p{N}`, `\\p{Nd}`, `\\pL`, `\\PL`, `\\p{Letter}`, `\\p{greek}`, `\\p{^Greek}`, `\\p{So}`, `\\p{Assigned}`, `\\p{Any}`, `\\p{ASCII}`, `\\p{lc}`, `\\p{Old_Italic}`, `\\p{Mc}`, `\\p{Nope}`} {
		list = append(list, text+` | explode | map([.] | implode | select(test("^`+class+`$"; "i"))) | add`)
	}
	list = append(list,
		`["a.b", "-", "a", "[", ":"] | map([test("[\\w-.]+"), test("[a\\d-z]"), test("[[:]"), test("^[[:a]+$")])`,
		`"a" | test("[[:nope:]]")`,
		`[2154523313681200.25, 0.1, 1e23, 5e-324, 1.7976931348623157e308, 123456789012345680000, 4.35, 0.000001234, 2.5e-7, 8.41e21, 9007199254740993] | map(. * 1.0), map(tostring)`,
		`reduce range(14) as $i (123456789012345678901237; . * .) | [. % 1000007, (. / 98765432109876543210987 | tostring | length)]`,
		`[98765432109876543210987654321098765432109876543210, -999999999999999999000000000000000000] | map(. % 12345678901234567890123, . / 999999999000000000, . * .)`,
	)
	at := docServer(t, map[string]string{"/api/doc": "{}"})
	same(t, list, func(q string) invocation {
		return invocation{url: at, args: []string{"api", "/doc?fields=x", "--jq", q}}
	})
}

// TestParityOddNames names files and folders in Latin-1, which is not UTF-8.
func TestParityOddNames(t *testing.T) {
	t.Parallel()
	if runtime.GOOS != "linux" {
		t.Skip("other systems store names as Unicode")
	}
	b := builds(t)
	const odd = "caf\xe9"
	for _, c := range []struct {
		name string
		args []string
		home bool   // with HOME in an odd folder, and the login there
		rust string // refused with this by ytrack only, because it could write elsewhere
	}{
		{name: "a comment file", args: []string{"issue", "comment", "add", "NSR-40", "--body-file", "{FILE}"}},
		{name: "a comment file after =", args: []string{"issue", "comment", "add", "NSR-40", "--body-file={FILE}"}},
		{name: "a field from a file", args: []string{"api", "/issues/NSR-40/comments", "-F", "text=@{FILE}"}},
		{name: "a missing file", args: []string{"issue", "comment", "add", "NSR-40", "--body-file", "{FILE}.no"}},
		{name: "an attachment", args: []string{"issue", "attach", "NSR-40", "{FILE}"}},
		{name: "a folder to download to", args: []string{"issue", "download", "NSR-40", "--dir", "{FILE}.d"}, rust: "the folder's name is not UTF-8; go into it and use --dir ."},
		{name: "a home folder", args: []string{"issue", "view", "NSR-40"}, home: true},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			run := func(bin string) outcome {
				yt, at := oddYouTrack(t, false)
				dir := filepath.Join(t.TempDir(), odd)
				if err := os.MkdirAll(filepath.Join(dir, ".config", "ytrack"), 0o700); err != nil {
					t.Fatal(err)
				}
				file := filepath.Join(dir, odd+".txt")
				if err := os.WriteFile(file, []byte("from an odd file"), 0o600); err != nil {
					t.Fatal(err)
				}
				var args []string
				for _, a := range c.args {
					args = append(args, strings.ReplaceAll(a, "{FILE}", file))
				}
				env := []string{"YTRACK_TOKEN=" + yt.Token}
				if c.home {
					env = []string{"HOME=" + dir, "YTRACK_HOST=", "YTRACK_TOKEN="}
					host := strings.TrimPrefix(at, "http://")
					for name, text := range map[string]string{
						"hosts.yml":       fmt.Sprintf("default_host: %q\nhosts:\n  %q:\n    url: %s\n    user: jdoe\n    storage: file\n", host, host, at),
						"credentials.yml": fmt.Sprintf("%q: %s\n", host, yt.Token),
					} {
						if err := os.WriteFile(filepath.Join(dir, ".config", "ytrack", name), []byte(text), 0o600); err != nil {
							t.Fatal(err)
						}
					}
				}
				o := runAt(t, bin, invocation{url: at, args: args, env: env})
				// The Go build leaves such a byte out of its messages; ytrack shows U+FFFD.
				clean := strings.NewReplacer(filepath.Dir(dir), "DIR", odd, "caf", "caf\uFFFD", "caf", strings.TrimPrefix(at, "http://"), "fake")
				o.stdout, o.stderr = clean.Replace(o.stdout), clean.Replace(o.stderr)
				for _, r := range yt.Requests() {
					body := r.Body
					if strings.HasSuffix(r.Path, "/attachments") {
						body = "" // The boundary is random, and the name is sent with U+FFFD.
					}
					o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s", r.Method, r.Path, r.RawQuery, body))
				}
				return o
			}
			if c.rust != "" {
				if got := run(b.rust); got.code != 1 || !strings.Contains(got.stderr, c.rust) || len(got.requests) > 0 {
					t.Errorf("%+v", got)
				}
				return
			}
			want := run(b.golang)
			if missing := strings.Contains(c.name, "missing"); missing != (want.code != 0) {
				t.Fatalf("Go: exit %d\n%s%s", want.code, want.stdout, want.stderr)
			}
			compare(t, run(b.rust), want)
		})
	}
}
