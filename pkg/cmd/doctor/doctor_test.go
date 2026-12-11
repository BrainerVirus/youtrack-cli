package doctor_test

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/zalando/go-keyring"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
	"github.com/BrainerVirus/youtrack-cli/internal/skill"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/doctor"
)

// doctorEnv is an isolated ytrack with a temp home, state, data and config
// folders, zsh as the login shell and the running binary as the only
// ytrack on PATH. It returns the env and the home folder.
func doctorEnv(t *testing.T) (*cmdtest.Env, string) {
	t.Helper()
	env := cmdtest.New(t)
	// Resolved, so paths match what the OS reports (macOS: /var is /private/var).
	home, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	for k, v := range map[string]string{
		"HOME": home, "USERPROFILE": home,
		"XDG_STATE_HOME":  filepath.Join(home, ".local", "state"),
		"XDG_DATA_HOME":   filepath.Join(home, ".local", "share"),
		"XDG_CONFIG_HOME": filepath.Join(home, ".config"),
		"LocalAppData":    filepath.Join(home, "AppData", "Local"),
		"SHELL":           "/bin/zsh", "FPATH": "",
		"CI": "", "BUILD_NUMBER": "", "RUN_ID": "",
		"YTRACK_NO_UPDATE_NOTIFIER": "", "YTRACK_NO_AUTO_UPGRADE": "", "YTRACK_TIMEOUT": "",
	} {
		t.Setenv(k, v)
	}
	bin := filepath.Join(home, ".local", "bin")
	exe := fakeBinary(t, bin)
	t.Setenv("PATH", bin)
	t.Cleanup(doctor.SetExecutable(exe))
	// The release notice runs (CI is cleared above): it must neither reach
	// GitHub nor start this test binary as a detached ytrack upgrade, which
	// on Windows holds its log open past the test.
	has := upgrade.HasVerifier()
	upgradetest.FakeSpawn(t, exe)
	withVerifier(t, has)
	env.Factory.RoundTripper = noGitHub{}
	env.Factory.WorkDir = func() (string, error) { return home, nil }
	return env, home
}

// noGitHub refuses requests to GitHub and sends the rest (the fake
// YouTrack) on.
type noGitHub struct{}

func (noGitHub) RoundTrip(req *http.Request) (*http.Response, error) {
	if gitHub(req) {
		return nil, errors.New("no network in tests")
	}
	return http.DefaultTransport.RoundTrip(req)
}

func gitHub(req *http.Request) bool {
	h := req.URL.Hostname()
	return h == "github.com" || strings.HasSuffix(h, ".github.com")
}

// withVerifier makes the build embed the release verifier (a release
// build) or not (go install) until the test ends.
func withVerifier(t *testing.T, has bool) {
	t.Helper()
	old := upgrade.HasVerifier
	upgrade.HasVerifier = func() bool { return has }
	t.Cleanup(func() { upgrade.HasVerifier = old })
}

func fakeBinary(t *testing.T, dir string) string {
	t.Helper()
	name := "ytrack"
	if runtime.GOOS == "windows" {
		name += ".exe"
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	p := filepath.Join(dir, name)
	if err := os.WriteFile(p, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	return p
}

// asRelease makes the env a release build, version, whose release check
// ran just now and found latest.
func asRelease(t *testing.T, env *cmdtest.Env, version, latest string, edit func(*update.State)) string {
	t.Helper()
	env.Factory.AppVersion = version
	withVerifier(t, true)
	path, err := update.StatePath()
	if err != nil {
		t.Fatal(err)
	}
	s := update.State{CheckedAt: time.Now(), LatestVersion: latest, LatestPublishedAt: time.Now().Add(-48 * time.Hour)}
	if edit != nil {
		edit(&s)
	}
	if err := update.WriteState(path, s); err != nil {
		t.Fatal(err)
	}
	return path
}

// runJSON runs ytrack doctor --json with args and returns the exit code and
// the checks by id.
func runJSON(t *testing.T, env *cmdtest.Env, args ...string) (int, map[string]doctor.Check, string) {
	t.Helper()
	env.Reset()
	code := env.Run(append([]string{"doctor", "--json"}, args...)...)
	checks, overall := parseJSON(t, env)
	return int(code), checks, overall
}

// parseJSON returns the checks by id and the overall status ytrack doctor
// --json printed.
func parseJSON(t *testing.T, env *cmdtest.Env) (map[string]doctor.Check, string) {
	t.Helper()
	var r struct {
		Checks  []doctor.Check `json:"checks"`
		Overall string         `json:"overall"`
	}
	if err := json.Unmarshal(env.Stdout.Bytes(), &r); err != nil {
		t.Fatalf("doctor --json printed %q (stderr %q): %v", env.Stdout, env.Stderr, err)
	}
	byID := map[string]doctor.Check{}
	for _, c := range r.Checks {
		byID[c.ID] = c
	}
	return byID, r.Overall
}

func want(t *testing.T, checks map[string]doctor.Check, id, status, summary string) doctor.Check {
	t.Helper()
	c, ok := checks[id]
	if !ok {
		ids := make([]string, 0, len(checks))
		for k := range checks {
			ids = append(ids, k)
		}
		t.Fatalf("no check %s; have %v", id, ids)
	}
	if c.Status != status || !strings.Contains(c.Summary, summary) {
		t.Errorf("%s = %s %q (fix %q), want %s containing %q", id, c.Status, c.Summary, c.Fix, status, summary)
	}
	if (c.Status == doctor.Pass) != (c.Fix == "") {
		t.Errorf("%s: status %s with fix %q; a fix goes with warn and fail only", id, c.Status, c.Fix)
	}
	return c
}

func installCompletion(t *testing.T, home string) {
	t.Helper()
	p := filepath.Join(home, ".local", "share", "zsh", "site-functions", "_ytrack")
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(p, []byte("#compdef ytrack\n"), 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestDoctorJSONSchema(t *testing.T) {
	// Completion in place, so no check depends on the login shell (Windows
	// checks none): the one warning is the second copy below.
	env, home := doctorEnv(t)
	installCompletion(t, home)
	other := filepath.Join(home, "other")
	fakeBinary(t, other)
	t.Setenv("PATH", filepath.Join(home, ".local", "bin")+string(os.PathListSeparator)+other)
	yt := cmdtest.NewFakeYouTrack(t, "")
	env.Login(yt)
	code := env.Run("doctor", "--json")
	var raw struct {
		Checks  []map[string]any `json:"checks"`
		Overall string           `json:"overall"`
	}
	if err := json.Unmarshal(env.Stdout.Bytes(), &raw); err != nil {
		t.Fatalf("not JSON: %v\n%s", err, env.Stdout)
	}
	var top map[string]any
	_ = json.Unmarshal(env.Stdout.Bytes(), &top)
	t.Run("given --json, it prints checks and overall only", func(t *testing.T) {
		if len(top) != 2 || top["checks"] == nil || top["overall"] == nil {
			t.Errorf("top-level keys = %v", top)
		}
	})
	t.Run("given --json, every check has exactly id, status, summary and fix", func(t *testing.T) {
		for _, c := range raw.Checks {
			keys := make([]string, 0, len(c))
			for k := range c {
				keys = append(keys, k)
			}
			slices.Sort(keys)
			if !slices.Equal(keys, []string{"fix", "id", "status", "summary"}) {
				t.Errorf("check keys = %v", keys)
			}
			if s := c["status"]; s != "pass" && s != "warn" && s != "fail" {
				t.Errorf("status %v", s)
			}
		}
	})
	t.Run("given only warnings, overall is warn and it exits 0", func(t *testing.T) {
		var warns []any
		for _, c := range raw.Checks {
			if c["status"] == "warn" {
				warns = append(warns, c["id"])
			}
		}
		if raw.Overall != "warn" || code != 0 || !slices.Equal(warns, []any{"ytrack.binary"}) {
			t.Errorf("overall %s, exit %d; stdout %s", raw.Overall, code, env.Stdout)
		}
	})
	t.Run("given --json, it prints no token", func(t *testing.T) {
		if strings.Contains(env.Stdout.String()+env.Stderr.String(), yt.Token) {
			t.Error("the token leaked")
		}
	})
}

func TestDoctorInstall(t *testing.T) {
	t.Run("given a release that is the only ytrack on PATH, the binary check passes", func(t *testing.T) {
		env, _ := doctorEnv(t)
		asRelease(t, env, "1.2.0", "1.2.0", nil)
		_, checks, _ := runJSON(t, env)
		want(t, checks, "ytrack.binary", doctor.Pass, "ytrack 1.2.0 (release")
		want(t, checks, "ytrack.version", doctor.Pass, "1.2.0 is the latest release")
		want(t, checks, "ytrack.upgrade", doctor.Pass, "release notice and background upgrade on")
	})
	t.Run("given another ytrack first on PATH, it warns and names it", func(t *testing.T) {
		env, home := doctorEnv(t)
		other := filepath.Join(home, "other")
		fakeBinary(t, other)
		t.Setenv("PATH", other+string(os.PathListSeparator)+filepath.Join(home, ".local", "bin"))
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "ytrack.binary", doctor.Warn, "on PATH runs ~"+string(filepath.Separator)+"other")
		if !strings.Contains(c.Fix, "remove ~"+string(filepath.Separator)+"other") {
			t.Errorf("fix = %q", c.Fix)
		}
	})
	t.Run("given a second copy later on PATH, it warns", func(t *testing.T) {
		env, home := doctorEnv(t)
		other := filepath.Join(home, "other")
		fakeBinary(t, other)
		t.Setenv("PATH", filepath.Join(home, ".local", "bin")+string(os.PathListSeparator)+other)
		_, checks, _ := runJSON(t, env)
		want(t, checks, "ytrack.binary", doctor.Warn, "other copies on PATH")
	})
	t.Run("given no ytrack on PATH, it warns with the folder to add", func(t *testing.T) {
		env, home := doctorEnv(t)
		t.Setenv("PATH", filepath.Join(home, "empty"))
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "ytrack.binary", doctor.Warn, "no ytrack on PATH")
		if !strings.HasPrefix(c.Fix, "add ~") {
			t.Errorf("fix = %q", c.Fix)
		}
	})
	t.Run("given a development build, it says so and compares no release", func(t *testing.T) {
		env, _ := doctorEnv(t)
		env.Factory.AppVersion = "0.8.0-2-gabc1234-dirty"
		_, checks, _ := runJSON(t, env)
		want(t, checks, "ytrack.binary", doctor.Pass, "development build")
	})
	t.Run("given a newer cached release, it warns with ytrack upgrade", func(t *testing.T) {
		env, _ := doctorEnv(t)
		asRelease(t, env, "1.2.0", "1.3.0", nil)
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "ytrack.version", doctor.Warn, "ytrack 1.3.0 is available (this is 1.2.0)")
		if c.Fix != "ytrack upgrade" {
			t.Errorf("fix = %q", c.Fix)
		}
	})
	t.Run("given a failed background upgrade, it warns with the error and the log", func(t *testing.T) {
		env, _ := doctorEnv(t)
		asRelease(t, env, "1.2.0", "1.3.0", func(s *update.State) {
			s.Auto.RecordAutoFailure("1.3.0", errors.New("checksum mismatch"), time.Now())
		})
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "ytrack.upgrade", doctor.Warn, "the background upgrade to 1.3.0 failed 1 time(s)")
		if !strings.Contains(c.Summary, "checksum mismatch") || !strings.Contains(c.Fix, "auto-upgrade.log") {
			t.Errorf("summary %q fix %q", c.Summary, c.Fix)
		}
	})
	t.Run("given a go install build without the verifier, it says so and fixes with go install", func(t *testing.T) {
		env, _ := doctorEnv(t)
		asRelease(t, env, "1.2.0", "1.3.0", nil)
		withVerifier(t, false)
		_, checks, _ := runJSON(t, env)
		want(t, checks, "ytrack.binary", doctor.Pass, "built from source, without the release verifier")
		c := want(t, checks, "ytrack.version", doctor.Warn, "ytrack 1.3.0 is available")
		if c.Fix != "go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest" {
			t.Errorf("fix = %q", c.Fix)
		}
		want(t, checks, "ytrack.upgrade", doctor.Pass, "background upgrade off (built from source")
	})
	t.Run("given YTRACK_NO_AUTO_UPGRADE, it says the background upgrade is off and why", func(t *testing.T) {
		env, _ := doctorEnv(t)
		asRelease(t, env, "1.2.0", "1.2.0", nil)
		t.Setenv("YTRACK_NO_AUTO_UPGRADE", "1")
		_, checks, _ := runJSON(t, env)
		want(t, checks, "ytrack.upgrade", doctor.Pass, "background upgrade off (YTRACK_NO_AUTO_UPGRADE)")
	})
}

func TestDoctorFiles(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("Unix permissions")
	}
	t.Run("given a credentials file other users can read, it fails with chmod 600", func(t *testing.T) {
		env, _ := doctorEnv(t)
		creds := filepath.Join(env.ConfigDir, "credentials.yml")
		if err := os.WriteFile(creds, []byte("h: t\n"), 0o644); err != nil {
			t.Fatal(err)
		}
		code, checks, _ := runJSON(t, env)
		c := want(t, checks, "files.config", doctor.Fail, "other users can read")
		if !strings.Contains(c.Fix, "chmod 600 ") || code != 1 {
			t.Errorf("fix %q, exit %d", c.Fix, code)
		}
	})
	t.Run("given a state folder that is not writable, it fails with the fix", func(t *testing.T) {
		if os.Geteuid() == 0 {
			t.Skip("root writes anywhere")
		}
		env, home := doctorEnv(t)
		state := filepath.Join(home, ".local", "state", "ytrack")
		if err := os.MkdirAll(state, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.Chmod(state, 0o500); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = os.Chmod(state, 0o700) })
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "files.state", doctor.Fail, "is not writable")
		if !strings.HasPrefix(c.Fix, "chmod u+rwx ") {
			t.Errorf("fix %q", c.Fix)
		}
	})
	t.Run("given a missing cache folder, it passes: it is created on first use", func(t *testing.T) {
		env, home := doctorEnv(t)
		t.Setenv("YTRACK_CACHE_DIR", filepath.Join(home, "new-cache"))
		_, checks, _ := runJSON(t, env)
		want(t, checks, "files.cache", doctor.Pass, "created on first use")
	})
}

func TestDoctorHosts(t *testing.T) {
	t.Run("given no host, it fails and says to log in", func(t *testing.T) {
		env, _ := doctorEnv(t)
		code, checks, overall := runJSON(t, env)
		c := want(t, checks, "hosts.configured", doctor.Fail, "no YouTrack host is logged in")
		if c.Fix != "ytrack auth login" || code != 1 || overall != doctor.Fail {
			t.Errorf("fix %q, exit %d, overall %s", c.Fix, code, overall)
		}
	})
	t.Run("given a working host, every host check passes", func(t *testing.T) {
		env, home := doctorEnv(t)
		installCompletion(t, home)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		code, checks, overall := runJSON(t, env)
		k := yt.Key()
		want(t, checks, "hosts.configured", doctor.Pass, "1 logged-in host(s): "+k)
		want(t, checks, "hosts.default", doctor.Pass, "default host: "+k)
		want(t, checks, "hosts.folder", doctor.Pass, "this folder uses "+k+", chosen as the default host")
		want(t, checks, "keyring", doctor.Pass, "the OS keyring answers")
		want(t, checks, "token@"+k, doctor.Pass, "token from the OS keyring")
		want(t, checks, "reachable@"+k, doctor.Pass, yt.URL()+" answers")
		want(t, checks, "version@"+k, doctor.Pass, "YouTrack Server 2025.3 (build 1)")
		want(t, checks, "auth@"+k, doctor.Pass, "the token works")
		want(t, checks, "clock@"+k, doctor.Pass, "clock in sync")
		want(t, checks, "language@"+k, doctor.Pass, "UI language English (en_US)")
		if code != 0 || overall != doctor.Pass {
			t.Errorf("exit %d, overall %s: %s", code, overall, env.Stdout)
		}
	})
	t.Run("given a folder rule, it names the rule that picked the host", func(t *testing.T) {
		env, home := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		if code := env.Run("auth", "paths", "add", filepath.ToSlash(home)+"/**", "--host", yt.Key()); code != 0 {
			t.Fatal(env.Stderr)
		}
		_, checks, _ := runJSON(t, env)
		want(t, checks, "hosts.folder", doctor.Pass, "chosen by the folder rule "+filepath.ToSlash(home)+"/**")
	})
	t.Run("given a rejected token, the auth check fails with the login fix", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		yt.Token = "perm-other"
		code, checks, _ := runJSON(t, env)
		c := want(t, checks, "auth@"+yt.Key(), doctor.Fail, "rejected (HTTP 401)")
		if !strings.Contains(c.Fix, "ytrack auth login --host "+yt.Key()) || code != 1 {
			t.Errorf("fix %q, exit %d", c.Fix, code)
		}
	})
	t.Run("given a host that does not answer, the reachable check fails", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		yt.Server.Close()
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "reachable@"+yt.Key(), doctor.Fail, "cannot reach "+yt.URL())
		if !strings.Contains(c.Fix, "YTRACK_TIMEOUT") {
			t.Errorf("fix %q", c.Fix)
		}
		if _, ok := checks["auth@"+yt.Key()]; ok {
			t.Error("it checked the token on a host it cannot reach")
		}
	})
	t.Run("given a German UI, the language check passes: ytrack handles the language itself", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		yt.UILocale = "de_DE"
		env.Login(yt)
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "language@"+yt.Key(), doctor.Pass, "UI language Deutsch (de_DE)")
		if !strings.Contains(c.Summary, "ytrack sends `for:` as `Assignee:`") || c.Fix != "" {
			t.Errorf("summary %q, fix %q", c.Summary, c.Fix)
		}
	})
	t.Run("given a clock 10 minutes ahead, the clock check warns", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		env.Factory.Now = func() time.Time { return time.Now().Add(10 * time.Minute) }
		_, checks, _ := runJSON(t, env)
		want(t, checks, "clock@"+yt.Key(), doctor.Warn, "ahead of the host")
	})
	t.Run("given no stored token, the token check fails with the login fix", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		keyring.MockInit()
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "token@"+yt.Key(), doctor.Fail, "no token stored")
		if c.Fix != "ytrack auth login --host "+yt.Key() {
			t.Errorf("fix %q", c.Fix)
		}
	})
	t.Run("given a keyring that does not answer and a keyring host, the keyring check fails", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		keyring.MockInitWithError(errors.New("dbus: no session bus"))
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "keyring", doctor.Fail, "dbus: no session bus")
		if !strings.Contains(c.Fix, "--insecure-storage") {
			t.Errorf("fix %q", c.Fix)
		}
	})
	t.Run("given YTRACK_TIMEOUT, a slow host fails within it", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		h := hangHost(t, env)
		t.Setenv("YTRACK_TIMEOUT", "100ms")
		env.Reset()
		done := make(chan struct{})
		go func() {
			defer close(done)
			env.Run("doctor", "--json")
		}()
		// Only a backstop against a doctor that waits for the host: the host
		// answers after a minute at the earliest.
		select {
		case <-done:
		case <-time.After(10 * time.Second):
			t.Fatal("doctor still waits for a host that does not answer, 10 s past YTRACK_TIMEOUT=100ms")
		}
		if h.answered.Load() {
			t.Fatal("the hanging host answered: the doctor did not return within YTRACK_TIMEOUT")
		}
		checks, _ := parseJSON(t, env)
		// The host's deadline and each request's are both YTRACK_TIMEOUT;
		// whichever strikes first, the reason is the same.
		want(t, checks, "reachable@"+yt.Key(), doctor.Fail, "cannot reach "+yt.URL()+": no answer within 100ms (YTRACK_TIMEOUT)")
		if _, ok := checks["auth@"+yt.Key()]; ok {
			t.Error("it checked the token on a host that never answered")
		}
	})
}

func TestDoctorTimeBudget(t *testing.T) {
	t.Run("given a host that answers each request within YTRACK_TIMEOUT but all of them in more, every check still gets its full limit", func(t *testing.T) {
		env, _ := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		env.Factory.RoundTripper = slowTransport{delay: 150 * time.Millisecond}
		t.Setenv("YTRACK_TIMEOUT", "400ms")
		_, checks, _ := runJSON(t, env)
		want(t, checks, "reachable@"+yt.Key(), doctor.Pass, "answers")
		want(t, checks, "auth@"+yt.Key(), doctor.Pass, "the token works")
		want(t, checks, "language@"+yt.Key(), doctor.Pass, "(en_US)")
	})
}

// slowTransport answers every YouTrack request after delay; GitHub stays
// refused.
type slowTransport struct{ delay time.Duration }

func (t slowTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	if gitHub(req) {
		return nil, errors.New("no network in tests")
	}
	select {
	case <-time.After(t.delay):
	case <-req.Context().Done():
		return nil, req.Context().Err()
	}
	return http.DefaultTransport.RoundTrip(req)
}

// hangingHost is a YouTrack that takes every connection and never answers
// until the test ends (at most a minute).
type hangingHost struct {
	answered atomic.Bool
}

// hangHost sends env's YouTrack traffic to a hanging host from now on;
// GitHub stays refused.
func hangHost(t *testing.T, env *cmdtest.Env) *hangingHost {
	t.Helper()
	h := &hangingHost{}
	release := make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {
		select {
		case <-release:
		case <-time.After(time.Minute):
		}
		h.answered.Store(true)
	}))
	// Cleanups run last first: release the handlers, then close the server,
	// which waits for them.
	t.Cleanup(srv.Close)
	t.Cleanup(func() { close(release) })
	addr := srv.Listener.Addr().String()
	hang := &http.Transport{DialContext: func(ctx context.Context, network, _ string) (net.Conn, error) {
		var d net.Dialer
		return d.DialContext(ctx, network, addr)
	}}
	t.Cleanup(hang.CloseIdleConnections)
	env.Factory.RoundTripper = hangTransport{hang}
	return h
}

// hangTransport refuses requests to GitHub and sends the rest to a hanging
// host.
type hangTransport struct{ hang http.RoundTripper }

func (t hangTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	if gitHub(req) {
		return nil, errors.New("no network in tests")
	}
	return t.hang.RoundTrip(req)
}

func TestDoctorRestrictedHosts(t *testing.T) {
	setup := func(t *testing.T) (*cmdtest.Env, *cmdtest.FakeYouTrack, *cmdtest.FakeYouTrack) {
		t.Helper()
		env, home := doctorEnv(t)
		personal := cmdtest.NewFakeYouTrack(t, "")
		work := cmdtest.NewFakeYouTrack(t, "")
		work.Token = "perm-d29yaw==.d29yaw==.w0rkT0k3nValue"
		env.Login(personal)
		env.Login(work)
		if code := env.Run("auth", "paths", "add", filepath.ToSlash(filepath.Join(home, "work"))+"/**", "--host", work.Key()); code != 0 {
			t.Fatal(env.Stderr)
		}
		env.Reset()
		return env, personal, work
	}
	t.Run("given a host tied to other folders, it neither contacts nor names it", func(t *testing.T) {
		env, personal, work := setup(t)
		before := len(work.Requests())
		_, checks, _ := runJSON(t, env)
		if out := env.Stdout.String() + env.Stderr.String(); strings.Contains(out, work.Key()) {
			t.Errorf("the fenced host was named:\n%s", out)
		}
		if n := len(work.Requests()) - before; n != 0 {
			t.Errorf("the fenced host got %d request(s)", n)
		}
		want(t, checks, "hosts.configured", doctor.Pass, "1 more tied to other folders")
		want(t, checks, "auth@"+personal.Key(), doctor.Pass, "the token works")
	})
	t.Run("given --all-hosts, it checks the fenced host too", func(t *testing.T) {
		env, _, work := setup(t)
		_, checks, _ := runJSON(t, env, "--all-hosts")
		want(t, checks, "auth@"+work.Key(), doctor.Pass, "the token works")
	})
	t.Run("given --host, it checks only that host", func(t *testing.T) {
		env, personal, work := setup(t)
		before := len(personal.Requests())
		_, checks, _ := runJSON(t, env, "--host", work.Key())
		want(t, checks, "auth@"+work.Key(), doctor.Pass, "the token works")
		if _, ok := checks["auth@"+personal.Key()]; ok || len(personal.Requests()) != before {
			t.Error("--host also checked the other host")
		}
	})
}

func TestDoctorAgentSetup(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("completion is checked for zsh, bash and fish")
	}
	t.Run("given no completion for the login shell, it warns with the command", func(t *testing.T) {
		env, _ := doctorEnv(t)
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "completion", doctor.Warn, "zsh completion is not installed")
		if !strings.HasPrefix(c.Fix, "ytrack completion zsh > ~/.local/share/zsh/site-functions/_ytrack") {
			t.Errorf("fix %q", c.Fix)
		}
	})
	t.Run("given completion in place, it passes", func(t *testing.T) {
		env, home := doctorEnv(t)
		installCompletion(t, home)
		_, checks, _ := runJSON(t, env)
		want(t, checks, "completion", doctor.Pass, "zsh completion installed at ~/.local/share/zsh/site-functions/_ytrack")
	})
	t.Run("given a stale skill copy in the home folder, it warns with skill sync", func(t *testing.T) {
		env, home := doctorEnv(t)
		staleSkill(t, home)
		asRelease(t, env, "1.2.0", "1.2.0", nil)
		_, checks, _ := runJSON(t, env)
		c := want(t, checks, "skill", doctor.Warn, "out of date: ~/.agents/skills/ytrack (stale 1.0.0)")
		if c.Fix != "ytrack skill sync" {
			t.Errorf("fix %q", c.Fix)
		}
	})
}

func staleSkill(t *testing.T, home string) {
	t.Helper()
	if _, err := skill.Install(filepath.Join(home, ".agents", "skills"), "1.0.0"); err != nil {
		t.Fatal(err)
	}
}

func TestDoctorFix(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("the repairs covered here are Unix ones")
	}
	broken := func(t *testing.T) (*cmdtest.Env, string, []byte) {
		t.Helper()
		env, home := doctorEnv(t)
		yt := cmdtest.NewFakeYouTrack(t, "")
		env.Login(yt)
		staleSkill(t, home)
		asRelease(t, env, "1.2.0", "1.2.0", nil)
		if err := os.Chmod(filepath.Join(env.ConfigDir, "hosts.yml"), 0o644); err != nil {
			t.Fatal(err)
		}
		hostsYML, err := os.ReadFile(filepath.Join(env.ConfigDir, "hosts.yml"))
		if err != nil {
			t.Fatal(err)
		}
		return env, home, hostsYML
	}
	t.Run("given --fix --yes, it repairs skill copies, completion and permissions, and nothing else", func(t *testing.T) {
		env, home, hostsYML := broken(t)
		env.Reset()
		code := env.Run("doctor", "--fix", "--yes", "--json")
		if code != 0 {
			t.Fatalf("exit %d: %s %s", code, env.Stdout, env.Stderr)
		}
		var r struct{ Checks []doctor.Check }
		if err := json.Unmarshal(env.Stdout.Bytes(), &r); err != nil {
			t.Fatal(err)
		}
		for _, c := range r.Checks {
			if c.ID == "skill" || c.ID == "completion" || c.ID == "files.config" {
				if c.Status != doctor.Pass {
					t.Errorf("after --fix, %s = %s %q", c.ID, c.Status, c.Summary)
				}
			}
		}
		if _, err := os.Stat(filepath.Join(home, ".local", "share", "zsh", "site-functions", "_ytrack")); err != nil {
			t.Errorf("completion not installed: %v", err)
		}
		fi, _ := os.Stat(filepath.Join(env.ConfigDir, "hosts.yml"))
		if fi.Mode().Perm() != 0o600 {
			t.Errorf("hosts.yml mode %v", fi.Mode().Perm())
		}
		after, _ := os.ReadFile(filepath.Join(env.ConfigDir, "hosts.yml"))
		if string(after) != string(hostsYML) {
			t.Errorf("--fix changed hosts.yml:\n%s\nwas\n%s", after, hostsYML)
		}
	})
	t.Run("given --fix without a terminal or --yes, it changes nothing and names --yes", func(t *testing.T) {
		env, home, _ := broken(t)
		env.Reset()
		code := env.Run("doctor", "--fix")
		if code != 1 || !strings.Contains(env.Stderr.String(), "pass --yes") {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
		if _, err := os.Stat(filepath.Join(home, ".local", "share", "zsh", "site-functions", "_ytrack")); err == nil {
			t.Error("it installed completion without confirmation")
		}
	})
	t.Run("given --fix on a terminal answered no, it changes nothing and exits 2", func(t *testing.T) {
		env, home, _ := broken(t)
		env.Interactive()
		env.Reset()
		env.Stdin.WriteString("n\n")
		code := env.Run("doctor", "--fix")
		if code != 2 {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
		if _, err := os.Stat(filepath.Join(home, ".local", "share", "zsh", "site-functions", "_ytrack")); err == nil {
			t.Error("it installed completion after a no")
		}
	})
	t.Run("given --yes without --fix, it is a usage error", func(t *testing.T) {
		env, _ := doctorEnv(t)
		if code := env.Run("doctor", "--yes"); !env.IsUsageError(code) {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
	})
}

func TestDoctorText(t *testing.T) {
	t.Run("given a failing check, it prints the fix under it and exits 1", func(t *testing.T) {
		env, _ := doctorEnv(t)
		code := env.Run("doctor")
		out := env.Stdout.String()
		if code != 1 || !strings.Contains(out, "X no YouTrack host is logged in\n  fix: ytrack auth login\n") {
			t.Errorf("exit %d:\n%s", code, out)
		}
		if !strings.Contains(out, "failed") {
			t.Errorf("no tally:\n%s", out)
		}
	})
}
