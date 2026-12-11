package upgrade_test

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

// fakeToken is an invented token; no real one appears in the tests.
const fakeToken = "gho_FAKEtokenFORtests0000000000000000"

var reset = time.Date(2026, 11, 21, 12, 47, 0, 0, time.UTC)

// rateLimitedWeb answers the REST API as rate-limited and, for each file in
// tamper, serves its bytes from the releases page instead of the real ones.
func rateLimitedWeb(tag string, tamper map[string][]byte) func(http.ResponseWriter, *http.Request) bool {
	limited := upgradetest.RateLimited(reset)
	return func(w http.ResponseWriter, r *http.Request) bool {
		for name, data := range tamper {
			if r.URL.Path == upgradetest.WebDownloadPath(tag, name) {
				_, _ = w.Write(data)
				return true
			}
		}
		return limited(w, r)
	}
}

func TestUpgradeRateLimited(t *testing.T) {
	t.Run("given the API rate-limited, it installs the latest release from the releases page, verified", func(t *testing.T) {
		rel := &upgradetest.Release{Version: "1.1.0"}
		fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.0.0"}, rel)
		fx.srv.Handle(rateLimitedWeb("v1.1.0", nil))
		if err := fx.run(t); err != nil {
			t.Fatalf("%v; stderr: %s", err, fx.env.Stderr)
		}
		if got, want := fx.binary(t), string(rel.BinaryFor("linux/amd64")); got != want {
			t.Errorf("binary = %q, want %q", got, want)
		}
		var web []string
		for _, p := range fx.srv.Requests() {
			if strings.Contains(p, "/releases/download/") {
				web = append(web, p)
			}
			if upgradetest.IsAssetAPIPath(p) || strings.HasPrefix(p, "/download/") {
				t.Errorf("fetched %s, want only the releases page", p)
			}
		}
		if len(web) != 3 {
			t.Errorf("releases page downloads = %q, want checksums, signature and archive", web)
		}
	})

	t.Run("given the API rate-limited, --version installs that release from the releases page", func(t *testing.T) {
		rel := &upgradetest.Release{Version: "1.0.5"}
		fx := newFixture(t, "bin/ytrack", rel, &upgradetest.Release{Version: "1.1.0"})
		fx.srv.Handle(rateLimitedWeb("v1.0.5", nil))
		if err := fx.run(t, "--version", "v1.0.5"); err != nil {
			t.Fatalf("%v; stderr: %s", err, fx.env.Stderr)
		}
		if got, want := fx.binary(t), string(rel.BinaryFor("linux/amd64")); got != want {
			t.Errorf("binary = %q, want %q", got, want)
		}
	})

	sums := upgrade.ChecksumsName("1.1.0")
	for name, tamper := range map[string]map[string][]byte{
		"a tampered archive":        {upgrade.ArchiveName("1.1.0", "linux", "amd64"): []byte("tampered archive")},
		"a tampered checksums file": {sums: []byte("0000000000000000000000000000000000000000000000000000000000000000  ytrack_1.1.0_linux_amd64.tar.gz\n")},
		"a tampered signature":      {upgrade.BundleName("1.1.0"): []byte(`{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}`)},
	} {
		t.Run("given "+name+" on the releases page, it refuses and leaves the binary untouched", func(t *testing.T) {
			fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.1.0"})
			fx.srv.Handle(rateLimitedWeb("v1.1.0", tamper))
			err := fx.run(t)
			if err == nil || !strings.Contains(err.Error(), "refusing to upgrade") || !strings.Contains(err.Error(), "was not changed") {
				t.Fatalf("err = %v, want a refusal", err)
			}
			if got := fx.binary(t); got != oldBinary {
				t.Errorf("binary = %q, want it unchanged", got)
			}
		})
	}

	t.Run("given an unsigned release on the releases page, it refuses", func(t *testing.T) {
		fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.1.0", Unsigned: true})
		fx.srv.Handle(rateLimitedWeb("v1.1.0", nil))
		err := fx.run(t)
		if err == nil || !strings.Contains(err.Error(), "refusing to upgrade") || !strings.Contains(err.Error(), "no signature") {
			t.Fatalf("err = %v, want a refusal for the missing signature", err)
		}
		if got := fx.binary(t); got != oldBinary {
			t.Errorf("binary = %q, want it unchanged", got)
		}
	})

	t.Run("given the releases page failing too, it says when the limit resets and to set GH_TOKEN", func(t *testing.T) {
		fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.1.0"})
		limited := upgradetest.RateLimited(reset)
		fx.srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
			if r.URL.Path == upgradetest.LatestPagePath {
				w.WriteHeader(http.StatusBadGateway)
				return true
			}
			return limited(w, r)
		})
		err := fx.run(t)
		want := "GitHub's API is rate-limited until " + reset.Local().Format("15:04") + "; set GH_TOKEN (or log in with gh) and retry"
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("err = %v, want %q", err, want)
		}
	})
}

func TestUpgradeAutoRateLimitedKeepsTheSoak(t *testing.T) {
	now := time.Date(2026, 11, 18, 12, 0, 0, 0, time.UTC)

	t.Run("given a release whose publication time is unknown, it waits and changes nothing", func(t *testing.T) {
		fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.1.0", PublishedAt: now.Add(-48 * time.Hour)})
		fx.fixedNow(now)
		fx.srv.Handle(rateLimitedWeb("v1.1.0", nil))
		if err := fx.run(t, "--auto"); err != nil {
			t.Fatalf("%v; stderr: %s", err, fx.env.Stderr)
		}
		if fx.binary(t) != oldBinary {
			t.Error("binary changed")
		}
		if !strings.Contains(fx.env.Stderr.String(), "publication time is unknown") {
			t.Errorf("stderr = %q", fx.env.Stderr)
		}
		for _, p := range fx.srv.Requests() {
			if strings.Contains(p, "/download/") {
				t.Errorf("downloaded %s", p)
			}
		}
		if s := update.ReadState(statePath()); s.LatestVersion != "1.1.0" || !s.LatestPublishedAt.IsZero() || s.Auto.Failures != 0 {
			t.Errorf("state = %+v", s)
		}
	})

	t.Run("given that release cached with a publication time 2 days ago, it installs it", func(t *testing.T) {
		rel := &upgradetest.Release{Version: "1.1.0"}
		fx := newFixture(t, "bin/ytrack", rel)
		fx.fixedNow(now)
		if err := update.WriteState(statePath(), update.State{LatestVersion: "1.1.0", LatestPublishedAt: now.Add(-48 * time.Hour)}); err != nil {
			t.Fatal(err)
		}
		fx.srv.Handle(rateLimitedWeb("v1.1.0", nil))
		if err := fx.run(t, "--auto"); err != nil {
			t.Fatalf("%v; stderr: %s", err, fx.env.Stderr)
		}
		if got, want := fx.binary(t), string(rel.BinaryFor("linux/amd64")); got != want {
			t.Errorf("binary = %q, want %q", got, want)
		}
	})

	t.Run("given that release cached with a publication time 2 hours ago, it waits", func(t *testing.T) {
		fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.1.0"})
		fx.fixedNow(now)
		if err := update.WriteState(statePath(), update.State{LatestVersion: "1.1.0", LatestPublishedAt: now.Add(-2 * time.Hour)}); err != nil {
			t.Fatal(err)
		}
		fx.srv.Handle(rateLimitedWeb("v1.1.0", nil))
		if err := fx.run(t, "--auto"); err != nil {
			t.Fatal(err)
		}
		if fx.binary(t) != oldBinary {
			t.Error("binary changed")
		}
	})
}

// authLog records "<path> <Authorization>" per request.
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

func TestUpgradeTokenGoesOnlyToTheAPI(t *testing.T) {
	fx := newFixture(t, "bin/ytrack", &upgradetest.Release{Version: "1.1.0"})
	fx.token = fakeToken
	var main, objects authLog
	// The object storage is another host (port), as GitHub's redirect from
	// api.github.com to its object storage is.
	store := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		objects.add(r)
		fx.srv.Config.Handler.ServeHTTP(w, r)
	}))
	t.Cleanup(store.Close)
	fx.srv.SetObjectsURL(store.URL)
	cdn := cdnDown("", nil) // force the asset API path, which redirects to the store
	fx.srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
		main.add(r)
		return cdn(w, r)
	})
	if err := fx.run(t); err != nil {
		t.Fatalf("%v; stderr: %s", err, fx.env.Stderr)
	}
	var sawAPI bool
	for _, r := range main.all() {
		path, auth, _ := strings.Cut(r, " ")
		switch {
		case strings.HasPrefix(path, "/repos/"):
			sawAPI = true
			if auth != "Bearer "+fakeToken {
				t.Errorf("API request %s: Authorization %q", path, auth)
			}
		case auth != "":
			t.Errorf("download %s carried the token", path)
		}
	}
	if !sawAPI {
		t.Error("no API request")
	}
	got := objects.all()
	if len(got) == 0 {
		t.Fatal("the asset API did not redirect to the object storage")
	}
	for _, r := range got {
		if strings.Contains(r, fakeToken) {
			t.Errorf("the object storage got the token: %q", r)
		}
	}
}
