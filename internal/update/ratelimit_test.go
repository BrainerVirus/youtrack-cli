package update_test

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

// fakeToken is an invented token; no real one appears in the tests.
const fakeToken = "gho_FAKEtokenFORtests0000000000000000"

var reset = time.Date(2026, 11, 21, 12, 47, 0, 0, time.UTC)

func TestResolveTokenPrecedence(t *testing.T) {
	for _, tc := range []struct {
		name    string
		env     map[string]string
		gh      string
		want    string
		wantAsk bool
	}{
		{"given GH_TOKEN and GITHUB_TOKEN, GH_TOKEN wins", map[string]string{"GH_TOKEN": "gh-env", "GITHUB_TOKEN": "github-env"}, "gh-cli", "gh-env", false},
		{"given only GITHUB_TOKEN, it is used", map[string]string{"GITHUB_TOKEN": "github-env"}, "gh-cli", "github-env", false},
		{"given blank variables, the gh CLI's token is used", map[string]string{"GH_TOKEN": "  ", "GITHUB_TOKEN": ""}, "gh-cli", "gh-cli", true},
		{"given nothing at all, there is no token", nil, "", "", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var asked bool
			gh := func(context.Context) string { asked = true; return tc.gh }
			got := update.ResolveToken(context.Background(), func(k string) string { return tc.env[k] }, gh)
			if got != tc.want || asked != tc.wantAsk {
				t.Errorf("token = %q (gh asked: %v), want %q (gh asked: %v)", got, asked, tc.want, tc.wantAsk)
			}
		})
	}
}

// fakeGH puts a gh on PATH that runs script (sh) for `gh auth token
// --hostname github.com`, after appending a line to the returned file, and
// fails for anything else.
func fakeGH(t *testing.T, script string) (calls string) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the fake gh is a shell script")
	}
	dir := t.TempDir()
	calls = filepath.Join(dir, "calls")
	body := "#!/bin/sh\necho x >> '" + calls + "'\n" +
		"[ \"$*\" = \"auth token --hostname github.com\" ] || exit 2\n" + script + "\n"
	if err := os.WriteFile(filepath.Join(dir, "gh"), []byte(body), 0o755); err != nil {
		t.Fatal(err)
	}
	// First on PATH: a real gh further down is never reached.
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	return calls
}

func callCount(t *testing.T, calls string) int {
	t.Helper()
	b, err := os.ReadFile(calls)
	if errors.Is(err, os.ErrNotExist) {
		return 0
	}
	if err != nil {
		t.Fatal(err)
	}
	return strings.Count(string(b), "x")
}

func TestGHToken(t *testing.T) {
	t.Run("given gh logged in, it returns its token", func(t *testing.T) {
		fakeGH(t, "echo "+fakeToken)
		if got := update.GHToken(context.Background()); got != fakeToken {
			t.Errorf("token = %q", got)
		}
	})
	t.Run("given gh logged out, there is no token", func(t *testing.T) {
		fakeGH(t, "echo 'no oauth token found for github.com' >&2; exit 1")
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
	})
	t.Run("given gh printing something that is not a token, there is no token", func(t *testing.T) {
		fakeGH(t, "echo 'two words'")
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
	})
	t.Run("given gh too slow, it gives up within about a second", func(t *testing.T) {
		fakeGH(t, "exec sleep 10")
		start := time.Now()
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
		if d := time.Since(start); d > 3*time.Second {
			t.Errorf("waited %v", d)
		}
	})
	t.Run("given no gh on PATH, there is no token", func(t *testing.T) {
		t.Setenv("PATH", t.TempDir())
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
	})
}

func TestDefaultTokenAsksGHOncePerProcess(t *testing.T) {
	t.Setenv("GH_TOKEN", "")
	t.Setenv("GITHUB_TOKEN", "")
	calls := fakeGH(t, "echo "+fakeToken)
	for range 3 {
		if got := update.DefaultToken(context.Background()); got != fakeToken {
			t.Fatalf("token = %q", got)
		}
	}
	if n := callCount(t, calls); n != 1 {
		t.Errorf("gh ran %d times, want once", n)
	}
}

func TestEnvTokenNeverRunsGH(t *testing.T) {
	calls := fakeGH(t, "echo "+fakeToken)
	t.Setenv("GH_TOKEN", "")
	t.Setenv("GITHUB_TOKEN", "")
	if got := update.EnvToken(context.Background()); got != "" {
		t.Errorf("token = %q, want none", got)
	}
	t.Setenv("GITHUB_TOKEN", "from-env")
	if got := update.EnvToken(context.Background()); got != "from-env" {
		t.Errorf("token = %q", got)
	}
	if n := callCount(t, calls); n != 0 {
		t.Errorf("gh ran %d times", n)
	}
}

// authLog records the Authorization header of each request.
type authLog struct {
	mu  sync.Mutex
	got []string
}

func (a *authLog) add(r *http.Request) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.got = append(a.got, r.URL.Path+" "+r.Header.Get("Authorization"))
}

func (a *authLog) all() []string {
	a.mu.Lock()
	defer a.mu.Unlock()
	return append([]string(nil), a.got...)
}

const releaseJSON = `{"tag_name":"v1.1.0","html_url":"https://example.test/r","published_at":"2020-01-01T00:00:00Z"}`

func fixedToken(context.Context) string { return fakeToken }

func TestClientToken(t *testing.T) {
	t.Run("given a token, an API request over https carries it", func(t *testing.T) {
		var log authLog
		srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			log.add(r)
			_, _ = w.Write([]byte(releaseJSON))
		}))
		defer srv.Close()
		c := &update.Client{HTTP: srv.Client(), APIURL: srv.URL, Token: fixedToken}
		if _, err := c.Latest(context.Background()); err != nil {
			t.Fatal(err)
		}
		if got := log.all(); len(got) != 1 || !strings.HasSuffix(got[0], " Bearer "+fakeToken) {
			t.Errorf("requests = %q", got)
		}
	})

	t.Run("given no token, an API request carries no Authorization", func(t *testing.T) {
		var log authLog
		srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			log.add(r)
			_, _ = w.Write([]byte(releaseJSON))
		}))
		defer srv.Close()
		c := &update.Client{HTTP: srv.Client(), APIURL: srv.URL, Token: func(context.Context) string { return "" }}
		if _, err := c.Latest(context.Background()); err != nil {
			t.Fatal(err)
		}
		if got := log.all(); len(got) != 1 || !strings.HasSuffix(got[0], " ") {
			t.Errorf("requests = %q", got)
		}
	})

	t.Run("given an API root over http, the token is not sent", func(t *testing.T) {
		var log authLog
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			log.add(r)
			_, _ = w.Write([]byte(releaseJSON))
		}))
		defer srv.Close()
		c := &update.Client{HTTP: srv.Client(), APIURL: srv.URL, Token: fixedToken}
		_, _ = c.Latest(context.Background())
		for _, r := range log.all() {
			if strings.Contains(r, fakeToken) {
				t.Errorf("sent the token over http: %q", r)
			}
		}
	})

	t.Run("given a redirect to another host, the token is dropped", func(t *testing.T) {
		var other authLog
		dst := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			other.add(r)
			_, _ = w.Write([]byte(releaseJSON))
		}))
		defer dst.Close()
		src := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			http.Redirect(w, r, dst.URL+r.URL.Path, http.StatusFound)
		}))
		defer src.Close()
		c := &update.Client{HTTP: src.Client(), APIURL: src.URL, Token: fixedToken}
		if _, err := c.Latest(context.Background()); err != nil {
			t.Fatal(err)
		}
		got := other.all()
		if len(got) != 1 {
			t.Fatalf("other host requests = %q", got)
		}
		if strings.Contains(got[0], fakeToken) {
			t.Errorf("the other host got the token: %q", got[0])
		}
	})

	t.Run("given an API redirect to http, it refuses to follow", func(t *testing.T) {
		var plain authLog
		dst := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			plain.add(r)
			_, _ = w.Write([]byte(releaseJSON))
		}))
		defer dst.Close()
		src := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			http.Redirect(w, r, dst.URL+r.URL.Path, http.StatusFound)
		}))
		defer src.Close()
		c := &update.Client{HTTP: src.Client(), APIURL: src.URL, Token: fixedToken}
		_, err := c.Latest(context.Background())
		if err == nil || !strings.Contains(err.Error(), "off https") {
			t.Errorf("err = %v, want a refusal", err)
		}
		if got := plain.all(); len(got) != 0 {
			t.Errorf("followed the redirect to http: %q", got)
		}
	})
}

// webClient is a client of srv for both the API and the releases page.
func webClient(srv *upgradetest.Server) *update.Client {
	return &update.Client{HTTP: srv.Client(), APIURL: srv.URL, WebURL: srv.URL, Token: fixedToken}
}

func newReleases(t *testing.T) *upgradetest.Server {
	t.Helper()
	return upgradetest.NewServer(t, upgradetest.NewSigstore(t),
		&upgradetest.Release{Version: "1.0.0"}, &upgradetest.Release{Version: "1.1.0"})
}

func TestRateLimitedClientUsesTheReleasesPage(t *testing.T) {
	t.Run("given the API rate-limited, Latest reads the tag from the releases/latest redirect", func(t *testing.T) {
		srv := newReleases(t)
		var web authLog
		limited := upgradetest.RateLimited(reset)
		srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
			if !strings.HasPrefix(r.URL.Path, "/repos/") {
				web.add(r)
			}
			return limited(w, r)
		})
		rel, err := webClient(srv).Latest(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		if rel.Tag != "v1.1.0" || !rel.FromWeb() || !rel.PublishedAt.IsZero() {
			t.Errorf("release = %+v, want v1.1.0 from the web with no publication time", rel)
		}
		if a := rel.Asset("checksums.txt"); a == nil || a.URL != srv.URL+upgradetest.WebDownloadPath("v1.1.0", "checksums.txt") || a.APIURL != "" {
			t.Errorf("asset = %+v", a)
		}
		for _, r := range web.all() {
			if strings.Contains(r, fakeToken) {
				t.Errorf("github.com got the token: %q", r)
			}
		}
	})

	t.Run("given the API rate-limited, Tag confirms the tag on its release page", func(t *testing.T) {
		srv := newReleases(t)
		srv.Handle(upgradetest.RateLimited(reset))
		rel, err := webClient(srv).Tag(context.Background(), "1.0.0")
		if err != nil || rel.Tag != "v1.0.0" || !rel.FromWeb() {
			t.Fatalf("release = %+v, err = %v", rel, err)
		}
		if _, err := webClient(srv).Tag(context.Background(), "9.9.9"); !errors.Is(err, update.ErrReleaseNotFound) {
			t.Errorf("err = %v, want ErrReleaseNotFound", err)
		}
	})

	for name, h := range map[string]func(http.ResponseWriter){
		"429 with Retry-After": func(w http.ResponseWriter) {
			w.Header().Set("Retry-After", "60")
			w.WriteHeader(http.StatusTooManyRequests)
		},
		"403 naming a secondary rate limit": func(w http.ResponseWriter) {
			w.WriteHeader(http.StatusForbidden)
			_, _ = w.Write([]byte(`{"message":"You have exceeded a secondary rate limit."}`))
		},
	} {
		t.Run("given "+name+", it falls back too", func(t *testing.T) {
			srv := newReleases(t)
			srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
				if strings.HasPrefix(r.URL.Path, "/repos/") {
					h(w)
					return true
				}
				return false
			})
			rel, err := webClient(srv).Latest(context.Background())
			if err != nil || rel.Tag != "v1.1.0" {
				t.Fatalf("release = %+v, err = %v", rel, err)
			}
		})
	}

	t.Run("given a plain 403, it does not fall back", func(t *testing.T) {
		srv := newReleases(t)
		srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
			if strings.HasPrefix(r.URL.Path, "/repos/") {
				w.WriteHeader(http.StatusForbidden)
				return true
			}
			return false
		})
		_, err := webClient(srv).Latest(context.Background())
		if err == nil || !strings.Contains(err.Error(), "HTTP 403") {
			t.Errorf("err = %v", err)
		}
		for _, p := range srv.Requests() {
			if p == upgradetest.LatestPagePath {
				t.Error("asked the releases page")
			}
		}
	})

	for name, loc := range map[string]string{
		"another host":   "https://example.invalid/BrainerVirus/youtrack-cli/releases/tag/v9.9.9",
		"another repo":   "/someone/else/releases/tag/v9.9.9",
		"no version tag": "/BrainerVirus/youtrack-cli/releases/tag/nightly",
		"a nested path":  "/BrainerVirus/youtrack-cli/releases/tag/v9.9.9/../../x",
		"plain http":     "http://HOST/BrainerVirus/youtrack-cli/releases/tag/v9.9.9",
	} {
		t.Run("given the releases page redirecting to "+name+", it refuses the tag", func(t *testing.T) {
			srv := newReleases(t)
			limited := upgradetest.RateLimited(reset)
			srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
				if r.URL.Path == upgradetest.LatestPagePath {
					w.Header().Set("Location", strings.Replace(loc, "HOST", r.Host, 1))
					w.WriteHeader(http.StatusFound)
					return true
				}
				return limited(w, r)
			})
			rel, err := webClient(srv).Latest(context.Background())
			if err == nil {
				t.Fatalf("release = %+v, want an error", rel)
			}
		})
	}

	t.Run("given the releases page failing too, it says when the limit resets and how to lift it", func(t *testing.T) {
		srv := newReleases(t)
		limited := upgradetest.RateLimited(reset)
		srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
			if r.URL.Path == upgradetest.LatestPagePath {
				w.WriteHeader(http.StatusServiceUnavailable)
				return true
			}
			return limited(w, r)
		})
		_, err := webClient(srv).Latest(context.Background())
		want := "GitHub's API is rate-limited until " + reset.Local().Format("15:04") + "; set GH_TOKEN (or log in with gh) and retry"
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("err = %v, want it to contain %q", err, want)
		}
		var rl *update.RateLimitError
		if !errors.As(err, &rl) || !rl.Reset.Equal(reset) {
			t.Errorf("err = %#v, want a RateLimitError until %v", err, reset)
		}
	})

	t.Run("given a custom API root and no web root, it does not guess github.com", func(t *testing.T) {
		srv := newReleases(t)
		srv.Handle(upgradetest.RateLimited(reset))
		c := &update.Client{HTTP: srv.Client(), APIURL: srv.URL}
		_, err := c.Latest(context.Background())
		var rl *update.RateLimitError
		if !errors.As(err, &rl) {
			t.Errorf("err = %v, want a RateLimitError", err)
		}
	})
}

func TestRateLimitedRefreshKeepsTheSoak(t *testing.T) {
	now := time.Date(2026, 11, 18, 12, 0, 0, 0, time.UTC)
	published := now.Add(-48 * time.Hour)

	t.Run("given the cached latest release, a web refresh keeps its publication time", func(t *testing.T) {
		srv := newReleases(t)
		srv.Handle(upgradetest.RateLimited(reset))
		path := filepath.Join(t.TempDir(), "state.yml")
		if err := update.WriteState(path, update.State{LatestVersion: "1.1.0", LatestPublishedAt: published}); err != nil {
			t.Fatal(err)
		}
		if _, err := update.Refresh(context.Background(), webClient(srv), path, "1.0.0", now); err != nil {
			t.Fatal(err)
		}
		if s := update.ReadState(path); s.LatestVersion != "1.1.0" || !s.LatestPublishedAt.Equal(published) {
			t.Errorf("state = %+v", s)
		}
	})

	t.Run("given a release new to the cache, a web refresh leaves its publication time unknown, so no background upgrade is due", func(t *testing.T) {
		srv := newReleases(t)
		srv.Handle(upgradetest.RateLimited(reset))
		path := filepath.Join(t.TempDir(), "state.yml")
		if err := update.WriteState(path, update.State{LatestVersion: "1.0.5", LatestPublishedAt: published}); err != nil {
			t.Fatal(err)
		}
		n, err := update.Refresh(context.Background(), webClient(srv), path, "1.0.0", now)
		if err != nil || n == nil || n.Latest != "1.1.0" {
			t.Fatalf("notice = %+v, err = %v", n, err)
		}
		s := update.ReadState(path)
		if s.LatestVersion != "1.1.0" || !s.LatestPublishedAt.IsZero() || s.AutoDue("1.0.0", now) {
			t.Errorf("state = %+v, want 1.1.0 cached with no publication time and no upgrade due", s)
		}
	})
}
