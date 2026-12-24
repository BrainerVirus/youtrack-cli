package upgrade

import (
	"bytes"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

func TestGoToRustAndBack(t *testing.T) {
	b := built(t)
	gh := newGitHub(t, release(t, oldVersion, b.goOld), release(t, newVersion, b.rustNew))
	w := install(t, b.goOld, "bin/ytrack", gh)

	r := w.run("upgrade")
	if r.code != 0 || !strings.Contains(r.stderr, "Upgraded ytrack 0.10.1 to 0.11.0") {
		t.Fatalf("given the Go build, upgrade exits %d: %s", r.code, r.stderr)
	}
	if !bytes.Equal(w.installed(), read(t, b.rustNew)) {
		t.Fatal("the installed file is not the Rust binary")
	}
	if v := w.run("version"); v.code != 0 || !strings.HasPrefix(v.stdout, "ytrack version 0.11.0") {
		t.Fatalf("the Rust binary's version: %+v", v)
	}

	r = w.run("upgrade", "--version", "v0.10.1")
	if r.code != 0 || !strings.Contains(r.stderr, "Upgraded ytrack 0.11.0 to 0.10.1") {
		t.Fatalf("given the Rust build, upgrade --version exits %d: %s", r.code, r.stderr)
	}
	if !bytes.Equal(w.installed(), read(t, b.goOld)) {
		t.Fatal("the installed file is not the Go binary")
	}
	if v := w.run("version"); v.code != 0 || !strings.HasPrefix(v.stdout, "ytrack version 0.10.1") {
		t.Fatalf("the Go binary's version: %+v", v)
	}
	if left := w.leftovers(); len(left) > 0 {
		t.Errorf("left behind: %v", left)
	}
}

// scenario is one run that the Go and the Rust build must handle alike.
type scenario struct {
	name     string
	releases []*upgradetest.Release
	handle   func(http.ResponseWriter, *http.Request) bool
	state    *update.State
	lock     bool
	exe      string // bin/ytrack when empty
	env      []string
	args     []string
	source   bool   // builds without a verifier
	dev      bool   // development builds
	upgrades bool   // the binary is replaced; otherwise it must not change
	code     int    // the exit code
	says     string // part of the output, so two equal but wrong runs fail
}

func ago(d time.Duration) time.Time { return time.Now().Add(-d).Truncate(time.Second) }

// on answers requests whose path contains part with h.
func on(part string, h http.HandlerFunc) func(http.ResponseWriter, *http.Request) bool {
	return func(w http.ResponseWriter, r *http.Request) bool {
		if !strings.Contains(r.URL.Path, part) {
			return false
		}
		h(w, r)
		return true
	}
}

func status(code int) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(code) }
}

func redirect(to string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) { http.Redirect(w, r, to, http.StatusFound) }
}

const works = `[ "$1" = version ] && echo ytrack version 0.11.0 || echo refreshed 1 skill copy`

func scenarios() []scenario {
	newer := func() []*upgradetest.Release { return []*upgradetest.Release{scripted(newVersion, works)} }
	with := func(change func(*upgradetest.Release)) []*upgradetest.Release {
		r := newer()
		change(r[0])
		return r
	}
	limited := upgradetest.RateLimited(time.Now().Add(20 * time.Minute))
	const sums = "/ytrack_0.11.0_checksums.txt"
	const refused, same = "refusing to upgrade: ", "$DIR/bin/ytrack was not changed"
	return []scenario{
		{name: "a newer release", releases: newer(), upgrades: true, says: "refreshed 1 skill copy"},
		{name: "a named prerelease", releases: []*upgradetest.Release{{
			Version: "0.12.0-rc.1", Prerelease: true,
			Binary: func(string) []byte { return []byte("#!/bin/sh\necho 0.12.0-rc.1\n") },
		}}, args: []string{"--version", "0.12.0-rc.1"}, upgrades: true, says: "to 0.12.0-rc.1"},
		{name: "a new binary whose skill sync fails", releases: []*upgradetest.Release{
			scripted(newVersion, `[ "$1" = version ] && echo 0.11.0 || { echo broken; exit 3; }`),
		}, upgrades: true, says: "! the agent skills were not refreshed: `ytrack skill sync`: exit status 3: broken"},

		{name: "no signature", releases: with(func(r *upgradetest.Release) { r.Unsigned = true }), code: 1, says: "has no signature"},
		{name: "a signature of other bytes", releases: with(func(r *upgradetest.Release) { r.SignOther = true }), code: 1, says: "signature verification failed"},
		{name: "a signature by another workflow", releases: with(func(r *upgradetest.Release) {
			r.Subject = "https://github.com/BrainerVirus/youtrack-cli/.github/workflows/ci.yml@refs/heads/main"
		}), code: 1, says: same},
		{name: "a wrong checksum", releases: with(func(r *upgradetest.Release) { r.WrongChecksums = true }), code: 1, says: "checksum mismatch"},
		{name: "a checksums file that is too large", releases: newer(), handle: on("/download/v0.11.0"+sums, func(w http.ResponseWriter, _ *http.Request) {
			_, _ = w.Write(make([]byte, 1<<20+1))
		}), code: 1, says: "larger than 1048576 bytes"},
		{name: "a download redirected off https", releases: newer(), handle: on("/download/v0.11.0"+sums, redirect("http://github.com/x")), code: 1, says: "was redirected off https; " + same},
		{name: "an API redirected off https", releases: newer(), handle: on("/releases/latest", redirect("http://api.github.com/x")), code: 1, says: "redirected off https"},
		{name: "endless redirects", releases: newer(), handle: on("/releases/latest", redirect("https://api.github.com/releases/latest")), code: 1, says: "stopped after 10 redirects"},
		{name: "a binary that fails", releases: []*upgradetest.Release{scripted(newVersion, "exit 7")}, code: 1, says: refused + "the new binary failed `ytrack version`: exit status 7"},
		{name: "a binary of another version", releases: []*upgradetest.Release{scripted(newVersion, "echo 0.9.9")}, code: 1, says: "does not name 0.11.0"},
		{name: "a file that is no program", releases: []*upgradetest.Release{{Version: newVersion}}, code: 1, says: "exec format error"},

		{name: "a download that is broken, served by the API", releases: newer(), handle: on("/download/v0.11.0"+sums, status(502)), upgrades: true, says: "HTTP 502 (3 attempts); downloaded ytrack_0.11.0_checksums.txt.sigstore.json through the GitHub API instead"},
		{name: "a file missing everywhere", releases: newer(), handle: func(w http.ResponseWriter, r *http.Request) bool {
			gone := strings.HasPrefix(r.URL.Path, "/download/") || strings.HasPrefix(r.URL.Path, "/objects/")
			if gone {
				w.WriteHeader(http.StatusNotFound)
			}
			return gone
		}, code: 1, says: "; GitHub API fallback: "},
		{name: "a token", releases: newer(), env: []string{"GH_TOKEN= secret ", "GITHUB_TOKEN=other"}, handle: on("/download/v0.11.0"+sums, status(404)), upgrades: true},
		{name: "a spent rate limit", releases: newer(), handle: limited, upgrades: true, says: "to 0.11.0"},
		{name: "a spent rate limit and a named release", releases: newer(), handle: limited, args: []string{"--version", "v0.11.0"}, upgrades: true},
		{name: "a spent rate limit and no signature", releases: with(func(r *upgradetest.Release) { r.Unsigned = true }), handle: limited, code: 1, says: "has no signature"},
		{name: "a spent rate limit and an unknown release", releases: newer(), handle: limited, args: []string{"--version", "v9.0.0"}, code: 1, says: "release v9.0.0 not found"},
		{name: "a spent rate limit and a broken page", releases: newer(), handle: func(w http.ResponseWriter, r *http.Request) bool {
			return limited(w, r) || on("/releases/latest", status(503))(w, r)
		}, code: 1, says: "the releases page failed too"},
		{name: "a server error", releases: newer(), handle: on("/repos/", status(500)), code: 1, says: "GitHub answered HTTP 500"},

		{name: "--check with a newer release", releases: newer(), args: []string{"--check"}, says: "ytrack 0.11.0 is available (installed: 0.10.1)"},
		{name: "--check without one", releases: []*upgradetest.Release{{Version: oldVersion}}, args: []string{"--check"}, says: "up to date"},
		{name: "no newer release", releases: []*upgradetest.Release{{Version: oldVersion}}, says: "up to date"},
		{name: "no release", code: 1, says: "release not found"},
		{name: "an unknown release", releases: newer(), args: []string{"--version", "v9.0.0"}, code: 1, says: "release v9.0.0 not found"},
		{name: "the installed release", releases: []*upgradetest.Release{{Version: oldVersion}}, args: []string{"--version", "v0.10.1"}, says: "already installed"},
		{name: "another upgrade running", releases: newer(), lock: true, code: 1, says: "another ytrack upgrade is running"},

		{name: "Homebrew", exe: "Caskroom/ytrack/0.10.1/ytrack", says: "brew upgrade"},
		{name: "Scoop", exe: "scoop/apps/ytrack/current/ytrack", says: "scoop update"},
		{name: "WinGet", exe: "Microsoft/WinGet/Packages/x/ytrack", says: "winget upgrade"},
		{name: "Homebrew in the background", exe: "Caskroom/ytrack/0.10.1/ytrack", args: []string{"--auto"}, says: "not upgrading in the background"},
		{name: "a source build", source: true, releases: newer(), says: "go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest"},
		{name: "a source build and a named release", source: true, releases: newer(), args: []string{"--version", "v0.11.0"}, says: "cmd/ytrack@v0.11.0"},
		{name: "a source build in the background", source: true, releases: newer(), args: []string{"--auto"}, says: "built from source"},
		{name: "a development build", dev: true, releases: newer(), code: 1, says: "is a development build"},
		{name: "a development build and --check", dev: true, releases: newer(), args: []string{"--check"}, says: "a development build)"},
		{name: "a development build in the background", dev: true, releases: newer(), args: []string{"--auto"}, says: "is a development build"},

		{name: "a soaked release in the background", releases: with(func(r *upgradetest.Release) { r.PublishedAt = ago(25 * time.Hour) }), args: []string{"--auto"}, upgrades: true, says: "upgraded ytrack 0.10.1 to 0.11.0"},
		{name: "a fresh release in the background", releases: with(func(r *upgradetest.Release) { r.PublishedAt = ago(23 * time.Hour) }), args: []string{"--auto"}, says: "waiting 24h0m0s"},
		{name: "a second failure in the background", releases: []*upgradetest.Release{scripted(newVersion, "exit 7")}, args: []string{"--auto"}, state: &update.State{
			Auto: update.AutoState{StartedAt: ago(time.Hour), Failures: 1, Error: "x: y", RetryAt: ago(time.Minute)},
		}, code: 1, says: "exit status 7"},
		{name: "an active backoff in the background", releases: newer(), args: []string{"--auto"}, state: &update.State{
			Auto: update.AutoState{Failures: 1, RetryAt: time.Now().Add(time.Hour)},
		}, says: "next attempt after"},
		{name: "a lock in the background", releases: newer(), lock: true, args: []string{"--auto"}, says: "another ytrack upgrade is running"},
		{name: "a rate limit in the background", releases: newer(), handle: limited, args: []string{"--auto"}, says: "publication time is unknown"},
		{name: "a rate limit in the background and a cached time", releases: newer(), handle: limited, args: []string{"--auto"}, state: &update.State{
			LatestVersion: newVersion, LatestPublishedAt: ago(48 * time.Hour),
		}, upgrades: true},
		{name: "an unreachable API in the background", releases: newer(), handle: on("/repos/", status(500)), args: []string{"--auto"}, state: &update.State{
			LatestVersion: newVersion, LatestURL: "https://example.com/a", NotifiedAt: ago(time.Hour), NotifiedVersion: newVersion,
		}, code: 1, says: "HTTP 500"},
		{name: "--refresh", releases: newer(), args: []string{"--refresh"}},
		{name: "--refresh that fails", releases: newer(), handle: on("/repos/", status(500)), args: []string{"--refresh"}, state: &update.State{LatestVersion: "0.9.0"}, code: 1, says: "HTTP 500"},
	}
}

func TestRustUpgradesLikeGo(t *testing.T) {
	b := built(t)
	for _, s := range scenarios() {
		t.Run("given "+s.name+", both builds do the same", func(t *testing.T) {
			goBin, rustBin := b.goOld, b.rustOld
			switch {
			case s.source:
				goBin, rustBin = b.goSource, b.rustSource
			case s.dev:
				goBin, rustBin = b.goDev, b.rustDev
			}
			want, wantState, wantLog := s.run(t, goBin)
			got, gotState, gotLog := s.run(t, rustBin)
			if want.code != s.code || !strings.Contains(want.stdout+want.stderr, s.says) {
				t.Fatalf("the Go build does not do what this scenario is about: %+v", want)
			}
			if got != want {
				t.Errorf("got  %+v\nwant %+v", got, want)
			}
			if gotState != wantState {
				t.Errorf("state.yml: got\n%+v\nwant\n%+v", gotState, wantState)
			}
			if gotLog != wantLog {
				t.Errorf("requests: got\n%s\nwant\n%s", gotLog, wantLog)
			}
		})
	}
}

// run runs the scenario with bin and returns the outcome, the state file as Go
// loads it, and the requests GitHub got.
func (s *scenario) run(t *testing.T, bin string) (result, update.State, string) {
	t.Helper()
	gh := newGitHub(t, s.releases...)
	if s.handle != nil {
		gh.Handle(s.handle)
	}
	exe := s.exe
	if exe == "" {
		exe = "bin/ytrack"
	}
	w := install(t, bin, exe, gh)
	w.env = s.env
	if s.state != nil {
		w.writeState(*s.state)
	}
	if s.lock {
		release, err := upgrade.AcquireLock(w.state(upgrade.LockFile))
		if err != nil {
			t.Fatal(err)
		}
		defer release()
	}
	before := time.Now()
	r := w.run(append([]string{"upgrade"}, s.args...)...)
	if changed := !bytes.Equal(w.installed(), read(t, bin)); changed != s.upgrades {
		t.Errorf("%s: installed file changed: %v, want %v (%+v)", filepath.Base(bin), changed, s.upgrades, r)
	}
	if fi, err := os.Stat(w.exe); err != nil || fi.Mode().Perm() != 0o755 {
		t.Errorf("%s: mode %v, %v", filepath.Base(bin), fi.Mode(), err)
	}
	if left := w.leftovers(); len(left) > 0 && !s.lock {
		t.Errorf("%s: left behind: %v", filepath.Base(bin), left)
	}
	if strings.Contains(gh.log(), "PLAIN") {
		t.Errorf("%s: a request left https:\n%s", filepath.Base(bin), gh.log())
	}
	return r, w.stateSince(before), gh.log()
}

// stateSince is the state file with the times this run wrote replaced by
// markers, so two runs compare equal.
func (w *world) stateSince(before time.Time) update.State {
	w.t.Helper()
	path := w.state(update.StateFile)
	s := update.ReadState(path)
	if b, err := os.ReadFile(path); err == nil && s == (update.State{}) && !bytes.HasPrefix(b, []byte("checked_at: 0001")) {
		w.t.Errorf("Go cannot load the state file:\n%s", b)
	}
	if retry := s.Auto.RetryAt; !s.Auto.FailedAt.Before(before.Truncate(time.Second)) {
		s.Auto.RetryAt = time.Unix(0, 0).UTC().Add(retry.Sub(s.Auto.FailedAt)) // the backoff's length
	}
	for _, at := range []*time.Time{
		&s.CheckedAt, &s.LatestPublishedAt, &s.NotifiedAt,
		&s.Auto.StartedAt, &s.Auto.UpgradedAt, &s.Auto.FailedAt, &s.Auto.RetryAt,
	} {
		if since := at.Sub(before); since >= -time.Second && since < time.Minute {
			*at = time.Unix(1, 0)
		}
		*at = at.UTC().Truncate(time.Minute)
	}
	s.Auto.Error = w.clean(s.Auto.Error)
	return s
}

func TestStateIsShared(t *testing.T) {
	b := built(t)
	for _, order := range [][2]string{{b.goOld, b.rustOld}, {b.rustOld, b.goOld}} {
		first, second := filepath.Base(order[0]), filepath.Base(order[1])
		t.Run("given a failure "+first+" recorded, "+second+" waits for its backoff", func(t *testing.T) {
			gh := newGitHub(t, scripted(newVersion, "printf '\\033[31mno: \"way\" # \\303\\251\\n'"))
			w := install(t, order[0], "bin/ytrack", gh)
			if r := w.run("upgrade", "--auto"); r.code != 1 {
				t.Fatalf("%+v", r)
			}
			failed := update.ReadState(w.state(update.StateFile)).Auto
			if failed.Failures != 1 || !strings.Contains(failed.Error, `no: \"way\" # é`) {
				t.Fatalf("recorded %+v", failed)
			}
			if err := copyFile(order[1], w.exe); err != nil {
				t.Fatal(err)
			}
			w.gh.requests = nil
			if r := w.run("upgrade", "--auto"); r.code != 0 || !strings.HasPrefix(r.stderr, "the last background upgrade failed") {
				t.Errorf("%+v", r)
			}
			if log := gh.log(); log != "" {
				t.Errorf("asked GitHub during a backoff: %s", log)
			}
			if after := update.ReadState(w.state(update.StateFile)).Auto; after.Error != failed.Error || !after.RetryAt.Equal(failed.RetryAt) {
				t.Errorf("got %+v, want %+v", after, failed)
			}
		})
	}
}

func TestInterrupt(t *testing.T) {
	b := built(t)
	for _, bin := range []string{b.goOld, b.rustOld} {
		t.Run("given Ctrl-C during a download, "+filepath.Base(bin)+" cleans up and exits 2", func(t *testing.T) {
			gh := newGitHub(t, scripted(newVersion, works))
			started := make(chan struct{})
			gh.Handle(on("/download/v0.11.0/ytrack_0.11.0_checksums.txt", func(_ http.ResponseWriter, r *http.Request) {
				close(started)
				<-r.Context().Done()
			}))
			w := install(t, bin, "bin/ytrack", gh)
			cmd := w.command("upgrade")
			var stderr bytes.Buffer
			cmd.Stderr = &stderr
			if err := cmd.Start(); err != nil {
				t.Fatal(err)
			}
			<-started
			if !upgrade.LockHeld(w.state(upgrade.LockFile)) {
				t.Error("no lock during the download")
			}
			if err := cmd.Process.Signal(syscall.SIGINT); err != nil {
				t.Fatal(err)
			}
			_ = cmd.Wait()
			if code := cmd.ProcessState.ExitCode(); code != 2 || !strings.HasSuffix(stderr.String(), "\ncancelled\n") {
				t.Errorf("exit code %d, stderr %q", code, stderr.String())
			}
			if left := w.leftovers(); len(left) > 0 || !bytes.Equal(w.installed(), read(t, bin)) {
				t.Errorf("left behind: %v", left)
			}
		})
	}
}

// TestBackground runs an ordinary command and watches what it leaves running.
func TestBackground(t *testing.T) {
	b := built(t)
	for _, bin := range []string{b.goOld, b.rustOld} {
		name := filepath.Base(bin)
		needsWiring := func(t *testing.T) {
			t.Helper()
			if bin == b.rustOld && !b.wired {
				t.Skip("rust/src/main.rs does not call upgrade::notice::start yet")
			}
		}
		published := func() *upgradetest.Release {
			r := scripted(newVersion, works)
			r.PublishedAt = ago(time.Hour)
			return r
		}
		eventually := func(t *testing.T, w *world, what string, done func() bool) {
			t.Helper()
			for end := time.Now().Add(20 * time.Second); !done(); time.Sleep(20 * time.Millisecond) {
				if time.Now().After(end) {
					state, _ := os.ReadFile(w.state(update.StateFile))
					t.Fatalf("%s never happened; state.yml:\n%s\nrequests:\n%s", what, state, w.gh.log())
				}
			}
		}

		t.Run("given a due check and a slow GitHub, "+name+" does not wait and a detached refresh finishes it", func(t *testing.T) {
			needsWiring(t)
			gh := newGitHub(t, published())
			gh.Handle(on("/releases/latest", func(w http.ResponseWriter, _ *http.Request) { time.Sleep(700 * time.Millisecond) }))
			w := install(t, bin, "bin/ytrack", gh)
			started := time.Now()
			r := w.run("version")
			if took := time.Since(started); r.code != 0 || r.stderr != "" || took > 600*time.Millisecond {
				t.Errorf("took %s: %+v", took, r)
			}
			if update.Due(w.state(update.StateFile), time.Now()) {
				t.Error("the attempt is not recorded")
			}
			gh.Handle(nil)
			eventually(t, w, "the refresh", func() bool {
				return update.ReadState(w.state(update.StateFile)).LatestVersion == newVersion
			})
		})

		t.Run("given a soaked release, "+name+" upgrades itself after a command", func(t *testing.T) {
			needsWiring(t)
			gh := newGitHub(t, scripted(newVersion, works))
			w := install(t, bin, "bin/ytrack", gh)
			w.writeState(update.State{CheckedAt: ago(time.Minute), LatestVersion: newVersion, LatestPublishedAt: ago(48 * time.Hour)})
			if r := w.run("version"); r.code != 0 || r.stderr != "" {
				t.Errorf("%+v", r)
			}
			eventually(t, w, "the upgrade", func() bool {
				return update.ReadState(w.state(update.StateFile)).Auto.To == newVersion
			})
			eventually(t, w, "the end of the upgrade", func() bool { return len(w.leftovers()) == 0 })
			if bytes.Equal(w.installed(), read(t, bin)) {
				t.Error("the binary was not replaced")
			}
		})

		for why, env := range map[string]string{"CI": "CI=true", "the notifier turned off": "YTRACK_NO_UPDATE_NOTIFIER=1"} {
			t.Run("given "+why+", "+name+" neither checks nor upgrades", func(t *testing.T) {
				gh := newGitHub(t, scripted(newVersion, works))
				w := install(t, bin, "bin/ytrack", gh)
				w.env = []string{env}
				w.run("version")
				if log := gh.log(); log != "" {
					t.Errorf("asked GitHub: %s", log)
				}
				if _, err := os.Stat(w.state(update.StateFile)); !os.IsNotExist(err) {
					t.Errorf("wrote a state file: %v", err)
				}
			})
		}
	}
}
