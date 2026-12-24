package upgrade

import (
	"bytes"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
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
	rawState string // state.yml as text, instead of state
	lock     bool
	readOnly string // a directory made read-only for the run
	proxy    func(url string) []string
	refuse   int    // the proxy's answer, when not 200
	exe      string // bin/ytrack when empty
	env      []string
	args     []string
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

// latestIs makes the API name another release as the latest.
func latestIs(tag string) func(http.ResponseWriter, *http.Request) bool {
	return func(_ http.ResponseWriter, r *http.Request) bool {
		r.URL.Path = strings.Replace(r.URL.Path, "/releases/latest", "/releases/tags/"+tag, 1)
		return false
	}
}

func prerelease() *upgradetest.Release {
	r := scripted("0.12.0-rc.1", works)
	r.Prerelease = true
	return r
}

func status(code int) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(code) }
}

func redirect(to string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) { http.Redirect(w, r, to, http.StatusFound) }
}

const works = `[ "$1" = version ] && echo ytrack version 0.11.0 || echo refreshed 1 skill copy`

// deadProxy is an address nothing listens on.
const deadProxy = "http://127.0.0.1:9"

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
		{name: "a file that is always asked for too often", releases: newer(), handle: func(w http.ResponseWriter, r *http.Request) bool {
			return (strings.HasPrefix(r.URL.Path, "/download/") || strings.HasPrefix(r.URL.Path, "/objects/")) && on("/", status(429))(w, r)
		}, code: 1, says: "HTTP 429 (3 attempts); GitHub API fallback: "},
		{name: "a refusal that is no rate limit", releases: newer(), handle: on("/repos/", status(403)), code: 1, says: "GitHub answered HTTP 403"},
		{name: "a rate limit with a time to wait", releases: newer(), handle: func(w http.ResponseWriter, r *http.Request) bool {
			return on("/repos/", func(w http.ResponseWriter, _ *http.Request) {
				w.Header().Set("Retry-After", "0")
				w.WriteHeader(http.StatusTooManyRequests)
			})(w, r) || on("/releases/latest", status(503))(w, r)
		}, code: 1, says: "GitHub's API is rate-limited until "},
		{name: "an answer without a tag", releases: newer(), handle: on("/repos/", func(w http.ResponseWriter, _ *http.Request) {
			_, _ = w.Write([]byte(`{"message":"hello"}`))
		}), code: 1, says: "checking releases: the answer has no tag"},
		{name: "the second token variable", releases: newer(), env: []string{"GH_TOKEN= ", "GITHUB_TOKEN=second"}, args: []string{"--check"}, says: "0.11.0 is available"},
		{name: "a server error", releases: newer(), handle: on("/repos/", status(500)), code: 1, says: "GitHub answered HTTP 500"},

		{name: "--check with a newer release", releases: newer(), args: []string{"--check"}, says: "ytrack 0.11.0 is available (installed: 0.10.1)"},
		{name: "--check without one", releases: []*upgradetest.Release{{Version: oldVersion}}, args: []string{"--check"}, says: "up to date"},
		{name: "no newer release", releases: []*upgradetest.Release{{Version: oldVersion}}, says: "up to date"},
		{name: "no release", code: 1, says: "release not found"},
		{name: "an unknown release", releases: newer(), args: []string{"--version", "v9.0.0"}, code: 1, says: "release v9.0.0 not found"},
		{name: "the installed release", releases: []*upgradetest.Release{{Version: oldVersion}}, args: []string{"--version", "v0.10.1"}, says: "already installed"},
		{name: "another upgrade running", releases: newer(), lock: true, code: 1, says: "another ytrack upgrade is running"},

		{name: "a directory that is not writable", releases: newer(), readOnly: "bin", code: 1, says: "replacing $DIR/bin/ytrack: cannot write to $DIR/bin: open $DIR/bin/.ytrack.new-X: permission denied"},
		{name: "a state directory that cannot be made", releases: newer(), readOnly: "home", env: []string{"XDG_STATE_HOME="}, code: 1, says: "mkdir $DIR/home/.local: permission denied; try again"},
		{name: "a state file only Go's YAML rules can read", releases: []*upgradetest.Release{scripted(newVersion, "exit 7")}, args: []string{"--auto"}, rawState: "old: &old {latest_url: a, from: 1.10}\nlatest_version: 1.10\nchecked_at: 2026-12-01\nauto_upgrade:\n  <<: *old\n  failures: 2.0\n  started_at: 2026-12-01 10:00:00\n  announced: yes\n", code: 1, says: "exit status 7"},
		{name: "a state file Go cannot read", releases: []*upgradetest.Release{scripted(newVersion, "exit 7")}, args: []string{"--auto"}, rawState: "latest_version: 0.9.0\nauto_upgrade: {failures: two, retry_at: 2999-01-01}\n", code: 1, says: "exit status 7"},

		{name: "ALL_PROXY, which Go ignores", releases: newer(), proxy: func(string) []string { return []string{"ALL_PROXY=" + deadProxy, "all_proxy=" + deadProxy} }, upgrades: true},
		{name: "NO_PROXY for other hosts", releases: newer(), proxy: func(string) []string {
			return []string{"NO_PROXY=.api.github.com,otherapi.github.com,hub.com,github.com:80"}
		}, upgrades: true},
		{name: "a dead HTTP_PROXY", releases: newer(), proxy: func(string) []string { return []string{"HTTP_PROXY=" + deadProxy} }, upgrades: true},
		{name: "a proxy in lower case with a login and no scheme", releases: newer(), proxy: func(u string) []string {
			return []string{"HTTPS_PROXY=", "https_proxy=me:p%40ss@" + strings.TrimPrefix(u, "http://")}
		}, upgrades: true},
		{name: "a dead proxy", releases: newer(), proxy: func(string) []string { return []string{"HTTPS_PROXY=" + deadProxy} }, code: 1, says: "proxyconnect tcp: dial tcp 127.0.0.1:9: connect: connection refused"},
		{name: "a proxy that refuses", releases: newer(), refuse: http.StatusForbidden, code: 1, says: "Forbidden"},

		{name: "Homebrew", exe: "Caskroom/ytrack/0.10.1/ytrack", says: "brew upgrade"},
		{name: "Scoop", exe: "scoop/apps/ytrack/current/ytrack", says: "scoop update"},
		{name: "WinGet", exe: "Microsoft/WinGet/Packages/x/ytrack", says: "winget upgrade"},
		{name: "Homebrew in the background", exe: "Caskroom/ytrack/0.10.1/ytrack", args: []string{"--auto"}, says: "not upgrading in the background"},
		{name: "a development build", dev: true, releases: newer(), code: 1, says: "is a development build"},
		{name: "a development build and a named release", dev: true, releases: newer(), args: []string{"--version", "v0.11.0"}, upgrades: true, says: "Upgraded ytrack 0.10.1-3-gabc1234 to 0.11.0"},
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
		{name: "a prerelease as the latest in the background", releases: append(newer(), prerelease()), handle: latestIs("v0.12.0-rc.1"), args: []string{"--auto"}, says: "is up to date"},
		{name: "--refresh with a prerelease as the latest", releases: append(newer(), prerelease()), handle: latestIs("v0.12.0-rc.1"), args: []string{"--refresh"}, state: &update.State{LatestVersion: "0.9.0"}},
		{name: "--refresh", releases: newer(), args: []string{"--refresh"}},
		{name: "--refresh that fails", releases: newer(), handle: on("/repos/", status(500)), args: []string{"--refresh"}, state: &update.State{LatestVersion: "0.9.0"}, code: 1, says: "HTTP 500"},
	}
}

func TestRustUpgradesLikeGo(t *testing.T) {
	needsShell(t)
	b := built(t)
	for _, s := range scenarios() {
		t.Run("given "+s.name+", both builds do the same", func(t *testing.T) {
			t.Parallel()
			goBin, rustBin := b.goOld, b.rustOld
			if s.dev {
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
	if s.proxy != nil {
		w.env = append(w.env, s.proxy(gh.proxy.URL)...)
	}
	gh.reset(s.refuse)
	if s.rawState != "" {
		if err := os.MkdirAll(filepath.Dir(w.state(update.StateFile)), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(w.state(update.StateFile), []byte(s.rawState), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if s.readOnly != "" {
		w.readOnly(w.path(s.readOnly))
	}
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
	needsShell(t)
	b := built(t)
	written := map[string]string{}
	defer func() {
		if goLine, rustLine := written[filepath.Base(b.goOld)], written[filepath.Base(b.rustOld)]; goLine != rustLine {
			t.Errorf("the error in state.yml: Go writes\n%s\nRust writes\n%s", goLine, rustLine)
		}
	}()
	for _, order := range [][2]string{{b.goOld, b.rustOld}, {b.rustOld, b.goOld}} {
		first, second := filepath.Base(order[0]), filepath.Base(order[1])
		t.Run("given a failure "+first+" recorded, "+second+" waits for its backoff", func(t *testing.T) {
			gh := newGitHub(t, scripted(newVersion, "printf '\\033[31mno: \"way\" # \\303\\251\\n'"))
			w := install(t, order[0], "bin/ytrack", gh)
			if r := w.run("upgrade", "--auto"); r.code != 1 {
				t.Fatalf("%+v", r)
			}
			written[first] = errorLine(t, w)
			failed := update.ReadState(w.state(update.StateFile)).Auto
			if failed.Failures != 1 || !strings.Contains(failed.Error, `no: \"way\" # é`) {
				t.Fatalf("recorded %+v", failed)
			}
			if err := copyFile(order[1], w.exe); err != nil {
				t.Fatal(err)
			}
			gh.reset(0)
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

func errorLine(t *testing.T, w *world) string {
	t.Helper()
	for line := range strings.Lines(string(read(t, w.state(update.StateFile)))) {
		if strings.HasPrefix(line, "    error: ") {
			return w.clean(line)
		}
	}
	t.Error("no error in state.yml")
	return ""
}

func TestInterrupt(t *testing.T) {
	b := built(t)
	// Tells where it runs, then does not end by itself.
	const hang = `echo $$ > "$TMPDIR/pid"; while :; do :; done`
	for _, c := range []struct {
		name     string
		path     string // the request that never gets an answer
		script   string // the new binary
		upgrades bool
	}{
		{name: "the release check", path: "/releases/latest", script: works},
		{name: "a download", path: "/download/v0.11.0/ytrack_0.11.0_checksums.txt", script: works},
		{name: "the new binary's version", script: hang},
		{name: "skill sync", script: `[ "$1" = version ] && echo 0.11.0 && exit; ` + hang, upgrades: true},
	} {
		run := func(t *testing.T, bin string) result {
			gh := newGitHub(t, scripted(newVersion, c.script))
			started := make(chan struct{})
			if c.path != "" {
				gh.Handle(on(c.path, func(_ http.ResponseWriter, r *http.Request) {
					close(started)
					<-r.Context().Done()
				}))
			}
			w := install(t, bin, "bin/ytrack", gh)
			cmd := w.command("upgrade")
			ownGroup(cmd)
			var stderr bytes.Buffer
			cmd.Stderr = &stderr
			if err := cmd.Start(); err != nil {
				t.Fatal(err)
			}
			child := 0
			if c.path != "" {
				<-started
			} else {
				for end := time.Now().Add(20 * time.Second); child == 0; time.Sleep(5 * time.Millisecond) {
					b, _ := os.ReadFile(w.path("tmp/pid"))
					child, _ = strconv.Atoi(strings.TrimSpace(string(b)))
					if time.Now().After(end) {
						t.Fatal("the new binary never ran")
					}
				}
				_ = os.Remove(w.path("tmp/pid"))
			}
			if err := interrupt(cmd.Process); err != nil {
				t.Fatal(err)
			}
			_ = cmd.Wait()
			if left := w.leftovers(); len(left) > 0 {
				t.Errorf("%s left behind: %v", filepath.Base(bin), left)
			}
			if changed := !bytes.Equal(w.installed(), read(t, bin)); changed != c.upgrades {
				t.Errorf("%s: installed file changed: %v", filepath.Base(bin), changed)
			}
			if child != 0 {
				alive := func() bool { return signal(child, 0) == nil }
				for end := time.Now().Add(2 * time.Second); alive() && time.Now().Before(end); {
					time.Sleep(5 * time.Millisecond)
				}
				if alive() {
					_ = signal(child, syscall.SIGKILL)
					t.Errorf("%s left the new binary running", filepath.Base(bin))
				}
			}
			return result{stderr: w.clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
		}
		t.Run("given a signal during "+c.name+", both builds end the same", func(t *testing.T) {
			if c.path == "" {
				needsShell(t)
			}
			want, got := run(t, b.goOld), run(t, b.rustOld)
			code, says := 2, "cancelled\n"
			if c.upgrades {
				code, says = 0, "! the agent skills were not refreshed: `ytrack skill sync`: signal: killed: \n"
			}
			if want.code != code || !strings.HasSuffix(want.stderr, says) {
				t.Fatalf("the Go build: %+v", want)
			}
			if got != want {
				t.Errorf("got  %+v\nwant %+v", got, want)
			}
		})
	}
}

// A deliberate difference from Go, which installs whatever release the answer
// describes: a user who names a release gets that one or nothing.
func TestAnotherTagThanAskedFor(t *testing.T) {
	b := built(t)
	gh := newGitHub(t, scripted("0.9.0", "echo 0.9.0"), scripted(newVersion, works))
	gh.Handle(func(_ http.ResponseWriter, r *http.Request) bool {
		r.URL.Path = strings.Replace(r.URL.Path, "/tags/v0.11.0", "/tags/v0.9.0", 1)
		return false
	})
	w := install(t, b.rustOld, "bin/ytrack", gh)
	r := w.run("upgrade", "--version", "0.11.0")
	if r.code != 1 || r.stderr != "ytrack: refusing to upgrade: asked for release v0.11.0, but GitHub answered with \"v0.9.0\"\n" {
		t.Errorf("%+v", r)
	}
	if !bytes.Equal(w.installed(), read(t, b.rustOld)) || strings.Contains(gh.log(), "/download/") {
		t.Errorf("went on with the other release:\n%s", gh.log())
	}
}

// The binary as a release builds it: with Sigstore's real keys, so it must
// refuse what the suite's own Sigstore signed.
func TestReleaseBuildRefusesOtherSignatures(t *testing.T) {
	b := built(t)
	gh := newGitHub(t, scripted(newVersion, works))
	w := install(t, b.rustRelease, "bin/ytrack", gh)
	w.env = []string{"XDG_CACHE_HOME=" + w.path("cache")}
	r := w.run("upgrade")
	if strings.Contains(r.stderr, "TUF repository") {
		t.Fatalf("it never came to the signature: %s", r.stderr)
	}
	if r.code != 1 || !strings.Contains(r.stderr, "ytrack_0.11.0_checksums.txt: signature verification failed: ") ||
		!strings.HasSuffix(r.stderr, "; $DIR/bin/ytrack was not changed\n") {
		t.Errorf("%+v", r)
	}
	if !strings.Contains(gh.log(), tufHost+"/timestamp.json") {
		t.Errorf("did not ask for Sigstore's keys:\n%s", gh.log())
	}
	if !bytes.Equal(w.installed(), read(t, b.rustRelease)) || len(w.leftovers()) > 0 {
		t.Errorf("changed files: %v", w.leftovers())
	}
	// Remembered, so an older copy of the keys is refused later.
	cache := map[string]string{"darwin": "home/Library/Caches", "windows": "home"}[runtime.GOOS]
	if cache == "" {
		cache = "cache"
	}
	if kept, err := os.ReadDir(w.path(cache + "/ytrack/sigstore-trust")); len(kept) == 0 {
		t.Errorf("kept no keys: %v", err)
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
			gh.Handle(on("/releases/latest", func(w http.ResponseWriter, _ *http.Request) { time.Sleep(4 * time.Second) }))
			w := install(t, bin, "bin/ytrack", gh)
			started := time.Now()
			r := w.run("version")
			if took := time.Since(started); r.code != 0 || r.stderr != "" || took > 3*time.Second {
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
			gh := newGitHub(t, release(t, newVersion, b.rustNew))
			w := install(t, bin, "bin/ytrack", gh)
			w.writeState(update.State{CheckedAt: ago(time.Minute), LatestVersion: newVersion, LatestPublishedAt: ago(48 * time.Hour)})
			if r := w.run("version"); r.code != 0 || r.stderr != "" {
				t.Errorf("%+v", r)
			}
			eventually(t, w, "the upgrade", func() bool {
				return update.ReadState(w.state(update.StateFile)).Auto.To == newVersion
			})
			eventually(t, w, "the end of the upgrade", func() bool { return len(w.leftovers()) == 0 })
			if !bytes.Equal(w.installed(), read(t, b.rustNew)) {
				t.Error("the new binary is not installed")
			}
		})

		for why, change := range map[string]func(t *testing.T, w *world){
			"YTRACK_NO_AUTO_UPGRADE":           func(_ *testing.T, w *world) { w.env = []string{"YTRACK_NO_AUTO_UPGRADE=1"} },
			"auto_upgrade: false":              func(_ *testing.T, w *world) { w.config("auto_upgrade: false\n") },
			"check_update: no":                 func(_ *testing.T, w *world) { w.config("check_update: no\n") },
			"a config.yml that does not load":  func(_ *testing.T, w *world) { w.config("check_update: 3\n") },
			"a directory that is not writable": func(_ *testing.T, w *world) { w.readOnly(filepath.Dir(w.exe)) },
			"a running upgrade": func(t *testing.T, w *world) {
				release, err := upgrade.AcquireLock(w.state(upgrade.LockFile))
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(release)
			},
		} {
			t.Run("given a soaked release and "+why+", "+name+" starts no upgrade", func(t *testing.T) {
				w := install(t, bin, "bin/ytrack", newGitHub(t, scripted(newVersion, works)))
				w.writeState(update.State{CheckedAt: ago(time.Minute), LatestVersion: newVersion, LatestPublishedAt: ago(48 * time.Hour)})
				change(t, w)
				w.run("version")
				// Written before the upgrade starts.
				if s := update.ReadState(w.state(update.StateFile)); !s.Auto.StartedAt.IsZero() {
					t.Errorf("started one: %+v", s.Auto)
				}
			})
		}

		for why, env := range map[string]string{"another CI": "BUILD_NUMBER=7", "a CI run": "RUN_ID=7", "CI": "CI=true", "the notifier turned off": "YTRACK_NO_UPDATE_NOTIFIER=1"} {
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
