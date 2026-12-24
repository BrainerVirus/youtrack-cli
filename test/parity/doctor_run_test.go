package parity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// doctorLab is two servers that both builds ask, one build after the other.
type doctorLab struct {
	a, b *cmdtest.FakeYouTrack

	mu sync.Mutex
	// before may answer a request itself; n counts the requests of a run to
	// that server, from 1. It returns true when it did.
	before func(w http.ResponseWriter, r *http.Request, server string, n int) bool
	seen   map[string]int
	// busy is how many servers are answering now, and most the highest of it.
	busy, most int
}

func newDoctorLab(t *testing.T) *doctorLab {
	t.Helper()
	l := &doctorLab{seen: map[string]int{}}
	l.a, l.b = twoServers(t)
	for name, yt := range map[string]*cmdtest.FakeYouTrack{"a": l.a, "b": l.b} {
		// Names that hosts.yml does not have.
		yt.Login, yt.FullName = "zquill", "Zoe Quill"
		next := yt.Server.Config.Handler
		yt.Server.Config.Handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			l.mu.Lock()
			l.seen[name]++
			n, before := l.seen[name], l.before
			l.busy++
			l.most = max(l.most, l.busy)
			l.mu.Unlock()
			defer func() {
				l.mu.Lock()
				l.busy--
				l.mu.Unlock()
			}()
			if before == nil || !before(w, r, name, n) {
				next.ServeHTTP(w, r)
			}
		})
	}
	return l
}

// doctorCase is one run of doctor, or of another command, in a home folder
// with ytrack in ~/.local/bin, zsh as the login shell and no keyring.
type doctorCase struct {
	name string
	args string
	// files are written below the home folder, private unless loose.
	files map[string]string
	loose []string
	// do changes the home folder further.
	do     func(t *testing.T, home string)
	before func(w http.ResponseWriter, r *http.Request, server string, n int) bool
	env    []string
	// at is where the binary is; "" is .local/bin/ytrack.
	at string
	// code and want are what the Go build does, so a case that no longer shows
	// what its name says fails. want is in its stdout or stderr.
	code int
	want string
}

const (
	configAt = ".config/ytrack/"
	stateAt  = ".local/state/ytrack/"
	zshAt    = ".local/share/zsh/site-functions/_ytrack"
	oneLogin = "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", user: jdoe, storage: file}\n"
	twoLogin = oneLogin + "  \"{B}\": {url: \"http://{B}\", user: jdoe, storage: file}\n"
	fenced   = oneLogin + "  \"{B}\": {url: \"http://{B}\", user: jdoe, storage: file, paths: [\"/none/**\"]}\n"
	tokens   = "\"{A}\": \"{TOKEN}\"\n\"{B}\": \"{TOKEN B}\"\n"
)

// with is a login to the hosts in yaml, completion in place, and more files
// as pairs of a path and its text.
func with(yaml string, more ...string) map[string]string {
	files := map[string]string{configAt + "hosts.yml": yaml, configAt + "credentials.yml": tokens, zshAt: "#compdef ytrack\n"}
	for i := 0; i+1 < len(more); i += 2 {
		files[more[i]] = more[i+1]
	}
	return files
}

func (l *doctorLab) fill(s string) string {
	return strings.NewReplacer("{A}", l.a.Key(), "{B}", l.b.Key(), "{TOKEN}", l.a.Token, "{TOKEN B}", l.b.Token).Replace(s)
}

var (
	answeredIn = regexp.MustCompile(`answers \([0-9.]+m?s\)`)
	clockIs    = regexp.MustCompile(`clock is 10m(29|30|31)s`)
	// cutShort is a body that ran out of time. Go words it in one of three ways,
	// by which of its timers is first; the port in one of them.
	cutShort   = regexp.MustCompile(`response: (?:net/http: request canceled|context deadline exceeded)(?: \(Client\.Timeout[^)]*\))?`)
	traceTimes = regexp.MustCompile(`(Request at |failed after |/api/config in )[0-9TZ:.-]+(?:ms|s)?`)
	tempFile   = regexp.MustCompile(`(\.(?:_ytrack|skills|SKILL\.md|ytrack-skill-(?:new|old))[-.]*)[0-9]+(\.yml)?`)
)

// home makes the home folder of a case.
func (l *doctorLab) home(t *testing.T, c doctorCase, golang bool) (home, exe string) {
	t.Helper()
	// Not the folder's own name, a number: feedback looks for it in the text.
	home = filepath.Join(newHome(t), "hearth")
	if err := os.Mkdir(home, 0o700); err != nil {
		t.Fatal(err)
	}
	for name, text := range c.files {
		put(t, filepath.Join(home, name), l.fill(text))
		if err := os.Chmod(filepath.Join(home, name), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	for _, name := range c.loose {
		if err := os.Chmod(filepath.Join(home, name), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	at := c.at
	if at == "" {
		at = ".local/bin/ytrack"
	}
	exe = filepath.Join(home, at)
	install(t, golang, exe)
	if c.do != nil {
		c.do(t, home)
	}
	l.mu.Lock()
	l.before, l.seen, l.busy, l.most = c.before, map[string]int{}, 0, 0
	l.mu.Unlock()
	return home, exe
}

func (l *doctorLab) env(home, exe string, more []string) []string {
	env := []string{
		"HOME=" + home, "PWD=" + home, "PATH=" + filepath.Dir(exe), "SHELL=/bin/zsh", "TZ=UTC", "TMPDIR=" + home,
		"DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus", "XDG_RUNTIME_DIR=/nonexistent",
		// Nothing here may reach the network, whatever a build does.
		"HTTPS_PROXY=http://127.0.0.1:1",
	}
	for _, v := range more {
		env = append(env, l.fill(strings.ReplaceAll(v, "{HOME}", home)))
	}
	return env
}

// left adds what a run did to its outcome: the requests and the files.
func (l *doctorLab) left(t *testing.T, o outcome, home, exe string, sentA, sentB int) outcome {
	t.Helper()
	clean := func(s string) string {
		s = answeredIn.ReplaceAllString(strings.ReplaceAll(s, home, "HOME"), "answers (TIME)")
		s = traceTimes.ReplaceAllString(s, "${1}TIME")
		s = cutShort.ReplaceAllString(s, "response: context deadline exceeded")
		return tempFile.ReplaceAllString(clockIs.ReplaceAllString(s, "clock is 10m30s"), "${1}N$2")
	}
	o.stdout, o.stderr = clean(o.stdout), clean(o.stderr)
	for _, r := range append(l.a.Requests()[sentA:], l.b.Requests()[sentB:]...) {
		o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s %s", r.Method, r.Path, r.RawQuery, r.Header.Get("Authorization"), r.Header.Get("Accept")))
	}
	// Folders the case closed.
	_ = filepath.WalkDir(home, func(p string, d os.DirEntry, _ error) error {
		if d != nil && d.IsDir() {
			if fi, err := d.Info(); err == nil && fi.Mode().Perm()&0o700 != 0o700 {
				o.requests = append(o.requests, "closed "+clean(p))
				return os.Chmod(p, 0o700)
			}
		}
		return nil
	})
	if err := os.Remove(exe); err != nil {
		t.Fatal(err)
	}
	o.requests = append(o.requests, clean(tree(t, home)))
	for _, secret := range []string{l.a.Token, l.b.Token} {
		if strings.Contains(o.stdout+o.stderr, secret) {
			t.Error("it printed a token")
		}
	}
	return o
}

func (l *doctorLab) run(t *testing.T, c doctorCase, golang bool) outcome {
	t.Helper()
	home, exe := l.home(t, c, golang)
	sentA, sentB := len(l.a.Requests()), len(l.b.Requests())
	ctx, cancel := context.WithTimeout(t.Context(), 60*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, exe, words(l.fill(c.args)).args...)
	cmd.Dir, cmd.Env = home, l.env(home, exe, c.env)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	o := outcome{stdout: stdout.String(), stderr: stderr.String(), code: cmd.ProcessState.ExitCode()}
	return l.left(t, o, home, exe, sentA, sentB)
}

// both compares the builds on a case and returns what the port did.
func (l *doctorLab) both(t *testing.T, c doctorCase) outcome {
	t.Helper()
	want, got := l.run(t, c, true), l.run(t, c, false)
	compare(t, got, want)
	report := func(o outcome) string {
		return "== stdout\n" + o.stdout + "\n== stderr\n" + o.stderr + "\n== requests\n" + strings.Join(o.requests, "\n")
	}
	if d := firstDiff(report(got), report(want)); d != "" {
		t.Errorf("the first difference is %s", d)
	}
	// The cases expect a keyring that does not answer, which only the missing
	// bus of Linux gives: macOS always has one.
	aboutKeyring := slices.Contains([]string{`"overall": "warn"`, "cannot read the token", "X the OS keyring does not answer"}, c.want)
	if runtime.GOOS != "linux" && aboutKeyring {
		return got
	}
	if want.code != c.code || !strings.Contains(want.stdout+want.stderr, l.fill(c.want)) {
		t.Errorf("the Go build exits %d, want %d with %q\n%s%s", want.code, c.code, l.fill(c.want), want.stdout, want.stderr)
	}
	return got
}

func needsUnix(t *testing.T) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the homes have Unix paths and permissions")
	}
}

// program is a file that would run.
func program(at string) func(*testing.T, string) {
	return func(t *testing.T, home string) {
		t.Helper()
		put(t, filepath.Join(home, at), "#!/bin/sh\n")
		mode(at, 0o755)(t, home)
	}
}

func mode(at string, m os.FileMode) func(*testing.T, string) {
	return func(t *testing.T, home string) {
		t.Helper()
		if err := os.Chmod(filepath.Join(home, at), m); err != nil {
			t.Fatal(err)
		}
	}
}

func folder(at string, m os.FileMode) func(*testing.T, string) {
	return func(t *testing.T, home string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Join(home, at), 0o700); err != nil {
			t.Fatal(err)
		}
		mode(at, m)(t, home)
	}
}

func link(to, at string) func(*testing.T, string) {
	return func(t *testing.T, home string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(filepath.Join(home, at)), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(filepath.Join(home, to), filepath.Join(home, at)); err != nil {
			t.Fatal(err)
		}
	}
}

func all(do ...func(*testing.T, string)) func(*testing.T, string) {
	return func(t *testing.T, home string) {
		t.Helper()
		for _, f := range do {
			f(t, home)
		}
	}
}

// skillCopy is a copy of the skill at a version, as ytrack or npx left it.
func skillCopy(at, version string) func(*testing.T, string) {
	return func(t *testing.T, home string) {
		t.Helper()
		put(t, filepath.Join(home, at, "ytrack", "SKILL.md"), "---\nname: ytrack\ndescription: x\nmetadata:\n  version: \""+version+"\"\n---\n")
	}
}

// state is a state.yml whose release check found latest.
func state(latest, more string) string {
	return "checked_at: 2026-12-20T23:30:00-03:00\nlatest_version: " + latest + "\nlatest_published_at: 2026-12-19T10:00:00Z\n" + more
}

const (
	upgradeFailed = "auto_upgrade:\n    failed_version: 9.9.9\n    failed_at: 2026-12-21T10:00:00Z\n    error: \"checksum mismatch: a\\e[31m\"\n    failures: 2\n    retry_at: 2026-12-23T10:00:00Z\n"
	upgradeDone   = "auto_upgrade:\n    from: 0.9.0\n    to: 0.10.0\n    upgraded_at: 2026-12-21T23:30:00-03:00\n    announced: true\n"
)

var doctorInstallCases = []doctorCase{
	{name: "nothing yet", args: "doctor", code: 1, want: "X no YouTrack host is logged in\n  fix: ytrack auth login\n"},
	{name: "nothing yet, as JSON", args: "doctor --json", code: 1, want: `"overall": "fail"`},
	{name: "a login", args: "doctor", files: with(oneLogin), want: "the token works"},
	{name: "a login, as JSON", args: "doctor --json", files: with(oneLogin), want: `"overall": "warn"`},
	{name: "colors", args: "doctor", env: []string{"CLICOLOR_FORCE=1"}, code: 1, want: "\x1b[31mX\x1b[0m"},
	{name: "colors, as JSON", args: "doctor --json", env: []string{"CLICOLOR_FORCE=1"}, code: 1, want: `{`},
	{name: "colors off", args: "doctor", env: []string{"CLICOLOR_FORCE=1", "NO_COLOR=1"}, code: 1, want: "X no"},

	{name: "another ytrack first on PATH", args: "doctor", files: with(oneLogin), do: program("other/ytrack"), env: []string{"PATH={HOME}/other:{HOME}/.local/bin"}, want: "on PATH runs ~/other/ytrack instead"},
	{name: "more copies on PATH", args: "doctor", files: with(oneLogin), do: all(program("other/ytrack"), program("third/ytrack")), env: []string{"PATH={HOME}/.local/bin:{HOME}/other/:{HOME}/third:{HOME}/other"}, want: "other copies on PATH: ~/other/ytrack, ~/third/ytrack"},
	{name: "no ytrack on PATH", args: "doctor", files: with(oneLogin), env: []string{"PATH={HOME}/empty"}, want: "fix: add ~/.local/bin to PATH"},
	{name: "no PATH", args: "doctor", files: with(oneLogin), env: []string{"PATH="}, want: "no ytrack on PATH"},
	{name: "names on PATH that do not run", args: "doctor", files: with(oneLogin, "plain/ytrack", "x", "folder/ytrack/x", ""), env: []string{"PATH={HOME}/plain:{HOME}/folder::{HOME}/.local/bin"}, want: "at ~/.local/bin/ytrack\n"},
	{name: "a link to it on PATH", args: "doctor", files: with(oneLogin), do: link(".local/bin/ytrack", "links/ytrack"), env: []string{"PATH={HOME}/links:{HOME}/.local/bin"}, want: "at ~/.local/bin/ytrack\n"},
	{name: "a relative folder on PATH", args: "doctor", files: with(oneLogin), env: []string{"PATH=.local/bin"}, want: "on PATH runs .local/bin/ytrack instead"},
	{name: "Homebrew's", args: "doctor", at: ".linuxbrew/bin/ytrack", files: with(oneLogin, stateAt+"state.yml", state("99.0.0", "")), want: "fix: brew upgrade brainervirus/tap/ytrack"},

	{name: "a newer release", args: "doctor", files: with(oneLogin, stateAt+"state.yml", state("99.0.0", "")), want: "fix: ytrack upgrade\n"},
	{name: "the latest release", args: "doctor", files: with(oneLogin, stateAt+"state.yml", state("0.1.0", "")), want: "is the latest release (checked 2026-12-20)"},
	{name: "a state file that is not one", args: "doctor", files: with(oneLogin, stateAt+"state.yml", "[1"), want: "no release check has run yet"},
	{name: "a failed background upgrade", args: "doctor", files: with(oneLogin, stateAt+"state.yml", state("9.9.9", upgradeFailed)), want: "failed 2 time(s), last on 2026-12-21: checksum mismatch: a[31m; next try after 2026-12-23; log: ~/"},
	{name: "a background upgrade that worked", args: "doctor", files: with(oneLogin, stateAt+"state.yml", state("0.10.0", upgradeDone)), want: "upgraded 0.9.0 → 0.10.0 in the background on 2026-12-21"},
	{name: "an upgrade that runs now", args: "doctor", files: with(oneLogin, stateAt+"upgrade.lock", "1\n"), want: "; an upgrade is running now"},
	{name: "the lock of a crashed upgrade", args: "doctor", files: with(oneLogin, stateAt+"upgrade.lock", "1\n"), do: func(t *testing.T, home string) {
		t.Helper()
		old := time.Now().Add(-time.Hour)
		if err := os.Chtimes(filepath.Join(home, stateAt+"upgrade.lock"), old, old); err != nil {
			t.Fatal(err)
		}
	}, want: "release notice and background upgrade on\n"},
	{name: "a binary folder that is closed", args: "doctor", files: with(oneLogin), do: mode(".local/bin", 0o500), want: "background upgrade cannot run: ~/.local/bin is not writable"},
	{name: "no background upgrade", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_NO_AUTO_UPGRADE=1"}, want: "background upgrade off (YTRACK_NO_AUTO_UPGRADE)"},
	{name: "a variable that says no", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_NO_AUTO_UPGRADE=0", "YTRACK_NO_UPDATE_NOTIFIER=false"}, want: "release notice and background upgrade on\n"},
	{name: "no release check", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_NO_UPDATE_NOTIFIER=1"}, want: "no release check (off by YTRACK_NO_UPDATE_NOTIFIER)"},
	{name: "in CI", args: "doctor", files: with(oneLogin), env: []string{"BUILD_NUMBER=7"}, want: "background upgrade off (CI)"},
	{name: "check_update off", args: "doctor", files: with(oneLogin, configAt+"config.yml", "check_update: false\n"), want: "off (check_update: false in config.yml)"},
	{name: "auto_upgrade off", args: "doctor", files: with(oneLogin, configAt+"config.yml", "auto_upgrade: no\n"), want: "off (auto_upgrade: false in config.yml)"},
}

var doctorFileCases = []doctorCase{
	{name: "hosts.yml that others can read", args: "doctor", files: with(oneLogin), loose: []string{configAt + "hosts.yml"}, want: "! config folder"},
	{name: "credentials.yml that others can read", args: "doctor --json", files: with(oneLogin), loose: []string{configAt + "credentials.yml"}, code: 1, want: `"fix": "chmod 600 ~/.config/ytrack/credentials.yml"`},
	{name: "every config file open", args: "doctor", files: with(oneLogin, configAt+"config.yml", "timezone: UTC\n"), loose: []string{configAt + "credentials.yml", configAt + "hosts.yml", configAt + "config.yml"}, code: 1, want: "chmod 600 ~/.config/ytrack/hosts.yml && chmod 600 ~/.config/ytrack/config.yml && chmod 600"},
	{name: "a state folder that is closed", args: "doctor", files: with(oneLogin), do: folder(stateAt, 0o500), code: 1, want: "fix: chmod u+rwx ~/.local/state/ytrack (or"},
	{name: "a state folder that cannot be read", args: "doctor", files: with(oneLogin), do: folder(stateAt, 0o300), code: 1, want: "cannot be read: open"},
	{name: "a state folder that is a file", args: "doctor", files: with(oneLogin, ".local/state/ytrack", "x"), code: 1, want: "is a file, not a folder"},
	{name: "a cache folder nobody can make", args: "doctor", files: with(oneLogin), do: folder("closed", 0o500), env: []string{"YTRACK_CACHE_DIR={HOME}/closed/a/b"}, code: 1, want: "does not exist and ~/closed is not writable"},
	{name: "a cache folder below a file", args: "doctor", files: with(oneLogin, "plain", "x"), env: []string{"YTRACK_CACHE_DIR={HOME}/plain/b"}, code: 1, want: "not a directory"},
	{name: "a cache folder nobody can look into", args: "doctor", files: with(oneLogin), do: folder("closed", 0), env: []string{"YTRACK_CACHE_DIR={HOME}/closed/a"}, code: 1, want: "stat HOME/closed/a: permission denied"},
	{name: "folders written untidily", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_CONFIG_DIR={HOME}//.config/./ytrack/", "XDG_STATE_HOME={HOME}/x/..//s/", "YTRACK_CACHE_DIR=rel/cache/"}, want: "rel/cache/ (created on first use)"},
	{name: "a home that ends in a slash", args: "doctor", files: with(oneLogin), env: []string{"HOME={HOME}/"}, want: "HOME/.config/ytrack is readable"},
	{name: "no home", args: "doctor", env: []string{"HOME="}, code: 1, want: "cannot read the configuration: cannot locate the config directory: $HOME is not defined"},
	{name: "no home but folders", args: "doctor", env: []string{"HOME=", "XDG_CONFIG_HOME={HOME}/c", "XDG_STATE_HOME={HOME}/s"}, code: 1, want: "cannot read the list of skill copies: $HOME is not defined"},
	{name: "a config folder that is a link", args: "doctor", files: map[string]string{"real/hosts.yml": oneLogin, "real/credentials.yml": tokens}, do: link("real", ".config/ytrack"), want: "the token works"},

	{name: "completion for bash", args: "doctor", files: with(oneLogin), env: []string{"SHELL=/usr/bin/bash"}, want: "bash-completion (v2) loads it"},
	{name: "completion for fish", args: "doctor", files: with(oneLogin), env: []string{"SHELL=/usr/bin/fish", "XDG_CONFIG_HOME={HOME}/.config"}, want: "fish completion is not installed"},
	{name: "completion on FPATH", args: "doctor", files: with(oneLogin, zshAt, "", "fpath/_ytrack", "x"), env: []string{"FPATH=/none::{HOME}/fpath", "XDG_DATA_HOME={HOME}/d"}, want: "zsh completion installed at ~/fpath/_ytrack"},
	{name: "a data folder of its own", args: "doctor", files: with(oneLogin), env: []string{"XDG_DATA_HOME={HOME}/d"}, want: "add `fpath=(~/d/zsh/site-functions $fpath)`"},
	{name: "a shell without a check", args: "doctor", files: with(oneLogin), env: []string{"SHELL=/bin/ksh"}, want: "not checked for this shell"},
	{name: "no shell", args: "doctor", files: with(oneLogin), env: []string{"SHELL="}, want: "not checked for this shell"},

	{name: "skill copies of every kind", args: "doctor", files: with(oneLogin, "src/repo/.git/HEAD", "x"), do: all(
		skillCopy(".agents/skills", "0.1.0"), skillCopy(".claude/skills", "99.0.0"), skillCopy("src/repo/skills", "0.2.0"),
		func(t *testing.T, home string) {
			t.Helper()
			put(t, filepath.Join(home, stateAt, "skills.yml"), "synced: 0.1.0\ndirs:\n    - "+home+"/gone\n    - "+home+"/src/repo/skills\n")
		},
	), want: "1 of 4 skill copies at"},
}

// answerWith is an answer to every request for a path.
func answerWith(path string, status int, body string, headers ...string) func(http.ResponseWriter, *http.Request, string, int) bool {
	return func(w http.ResponseWriter, r *http.Request, _ string, _ int) bool {
		if r.URL.Path != path {
			return false
		}
		w.Header().Set("Content-Type", "application/json")
		for i := 0; i+1 < len(headers); i += 2 {
			w.Header()[headers[i]] = []string{headers[i+1]}
			if headers[i+1] == "" {
				w.Header()[headers[i]] = nil
			}
		}
		w.WriteHeader(status)
		_, _ = w.Write([]byte(body))
		return true
	}
}

const (
	configPath = "/api/config"
	mePath     = "/api/users/me"
	localePath = "/api/users/me/profiles/general"
	meBody     = `{"login":"zquill","fullName":"Zoe Quill"}`
)

func dateIn(d time.Duration) func(http.ResponseWriter, *http.Request, string, int) bool {
	return func(w http.ResponseWriter, r *http.Request, s string, n int) bool {
		return answerWith(mePath, 200, meBody, "Date", time.Now().Add(d).UTC().Format(http.TimeFormat))(w, r, s, n)
	}
}

// slow makes one server wait before each answer.
func slow(server string, d time.Duration) func(http.ResponseWriter, *http.Request, string, int) bool {
	return func(_ http.ResponseWriter, r *http.Request, s string, _ int) bool {
		if s == server {
			select {
			case <-time.After(d):
			case <-r.Context().Done():
			}
		}
		return false
	}
}

const refusing = "default_host: \"{A}\"\nhosts:\n  \"127.0.0.1:1\": {url: \"http://127.0.0.1:1\", user: x, storage: file}\n" +
	"  \"{A}\": {url: \"http://{A}\", user: jdoe, storage: file}\n  \"{B}\": {url: \"http://{B}\", user: jdoe, storage: file}\n"

var doctorHostCases = []doctorCase{
	{name: "two hosts", args: "doctor", files: with(twoLogin), want: "2 logged-in host(s)"},
	{name: "a host of other folders", args: "doctor", files: with(fenced), want: "1 more tied to other folders"},
	{name: "a host of other folders, all hosts", args: "doctor --all-hosts", files: with(fenced), want: "2 logged-in host(s)"},
	{name: "a host of other folders, named", args: "doctor --host {B}", files: with(fenced), want: "chosen by --host"},
	{name: "a host of other folders, in the environment", args: "doctor", files: with(fenced), env: []string{"YTRACK_HOST={B}"}, want: "chosen by YTRACK_HOST"},
	{name: "a default host of other folders is used", args: "doctor", files: with(strings.Replace(fenced, "default_host: \"{A}\"", "default_host: \"{B}\"", 1)), want: "2 logged-in host(s)"},
	{name: "no host for here", args: "doctor", files: with("hosts:\n  \"{A}\": {url: \"http://{A}\", storage: file, paths: [\"/none/**\"]}\n"), code: 1, want: "no logged-in host is meant for this folder"},
	{name: "a default of other folders", args: "doctor", files: with("default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", storage: file, paths: [\"/none/**\"]}\n  \"{B}\": {url: \"http://{B}\", storage: file, paths: [\"~/**\"]}\n"), want: "the default host is tied to other folders"},
	{name: "a folder rule", args: "doctor", files: with(strings.Replace(fenced, "/none", "~", 1)), want: "chosen by the folder rule ~/**"},
	{name: "no default host", args: "doctor", files: with("hosts:\n  \"{A}\": {url: \"http://{A}\", storage: file}\n"), code: 1, want: "no default host is set"},
	{name: "a default host that is not logged in", args: "doctor", files: with(strings.Replace(oneLogin, "default_host: \"{A}\"", "default_host: gone.example", 1)), code: 1, want: "the default host gone.example is not logged in", env: []string{"YTRACK_HOST={A}"}},
	{name: "a host that is no host", args: "doctor --host ftp://x", files: with(oneLogin), code: 1, want: "cannot pick a host for this folder"},
	{name: "no login and a bad host", args: "doctor --host ftp://x", code: 1, want: "no host for this folder (none logged in)"},
	{name: "a host and token of the environment", args: "doctor", env: []string{"YTRACK_HOST=http://{A}", "YTRACK_TOKEN={TOKEN}"}, want: "no host logged in; using {A} with YTRACK_TOKEN"},
	{name: "a token of the environment", args: "doctor", files: with(twoLogin), env: []string{"YTRACK_TOKEN={TOKEN}"}, want: "token from YTRACK_TOKEN"},
	{name: "a token for a default host that is not logged in", args: "doctor", files: with("default_host: \"http://{B}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", storage: file}\n"), env: []string{"YTRACK_TOKEN={TOKEN B}"}, code: 1, want: "! sending YTRACK_TOKEN to {B}"},
	{name: "no token", args: "doctor", files: with(oneLogin, configAt+"credentials.yml", ""), code: 1, want: "cannot read the token"},
	{name: "a host that keeps its token in the keyring", args: "doctor", files: with(strings.ReplaceAll(oneLogin, "file", "keyring")), code: 1, want: "X the OS keyring does not answer"},
	{name: "plain http elsewhere", args: "doctor", files: with("default_host: yt.invalid\nhosts:\n  yt.invalid: {url: \"http://yt.invalid\", storage: file}\n", configAt+"credentials.yml", "yt.invalid: perm-x\n"), env: []string{"HTTP_PROXY=http://127.0.0.1:1"}, code: 1, want: "! http://yt.invalid uses plain http"},
	{name: "YouTrack Cloud", args: "doctor", files: with("default_host: acme.youtrack.cloud\nhosts:\n  acme.youtrack.cloud: {url: \"https://acme.youtrack.cloud\", storage: file}\n", configAt+"credentials.yml", "acme.youtrack.cloud: perm-x\n"), code: 1, want: "cannot reach https://acme.youtrack.cloud"},
	{name: "traces", args: "doctor --debug --host nope.invalid", files: with(oneLogin), code: 1, want: "cannot reach https://nope.invalid"},

	{name: "a token that is rejected", args: "doctor", files: with(oneLogin, configAt+"credentials.yml", "\"{A}\": perm-wrong\n"), code: 1, want: "the token is rejected (HTTP 401)"},
	{name: "a token without the scope", args: "doctor", files: with(oneLogin), before: answerWith(mePath, 403, `{"error":"Forbidden"}`), code: 1, want: "refused (HTTP 403)"},
	{name: "an account that fails", args: "doctor", files: with(oneLogin), before: answerWith(mePath, 500, `{"error":"oops","error_description":"It broke"}`), code: 1, want: "cannot check the token: HTTP 500: It broke (oops)"},
	{name: "an account that is not JSON", args: "doctor", files: with(oneLogin), before: answerWith(mePath, 200, ""), code: 1, want: "cannot check the token: decoding /api/users/me response: EOF"},
	{name: "a version nobody may read", args: "doctor", files: with(oneLogin), before: answerWith(configPath, 404, `{}`), want: "YouTrack Server, version not reported (404 Not Found)"},
	{name: "no version", args: "doctor", files: with(oneLogin), before: answerWith(configPath, 200, `{"version":null,"build":"7"}`), want: "YouTrack Server, version not reported\n"},
	{name: "a version without a build", args: "doctor", files: with(oneLogin), before: answerWith(configPath, 200, `{"version":"2026.1"}`), want: "YouTrack Server 2026.1\n"},
	{name: "a page that is not YouTrack", args: "doctor", files: with(oneLogin), before: answerWith(configPath, 200, ``), code: 1, want: "cannot reach http://{A}: decoding"},
	{name: "a version with escapes", args: "doctor", files: with(oneLogin), before: answerWith(configPath, 200, `{"version":"1\u001b[31m\u2028<b>","build":"2\n3"}`), want: "YouTrack Server 1[31m"},
	{name: "a version with escapes, as JSON", args: "doctor --json", files: with(oneLogin), before: answerWith(configPath, 200, `{"version":"1\u001b[31m\u2028<b>&","build":"2\n3"}`), want: `1\u001b[31m\u2028<b>&`},

	{name: "a German account", args: "doctor", files: with(oneLogin), before: answerWith(localePath, 200, `{"locale":{"locale":"de_DE","language":"de","name":"Deutsch"}}`), want: "UI language Deutsch (de_DE): ytrack sends"},
	{name: "a British account", args: "doctor", files: with(oneLogin), before: answerWith(localePath, 200, `{"locale":{"locale":"EN_GB"}}`), want: "UI language  (EN_GB)\n"},
	{name: "no language", args: "doctor", files: with(oneLogin), before: answerWith(localePath, 200, `{"locale":null}`), want: "UI language unknown"},
	{name: "a language nobody may read", args: "doctor", files: with(oneLogin), before: answerWith(localePath, 403, `{}`), want: "UI language unknown"},
	{name: "a clock that is behind", args: "doctor", files: with(oneLogin), before: dateIn(10*time.Minute + 30*time.Second), want: "this computer's clock is 10m30s behind the host"},
	{name: "a clock that is ahead", args: "doctor", files: with(oneLogin), before: dateIn(-10*time.Minute - 30*time.Second), want: "this computer's clock is 10m30s ahead of the host"},
	{name: "a clock that is nearly right", args: "doctor", files: with(oneLogin), before: dateIn(90 * time.Second), want: "clock in sync"},
	{name: "no date", args: "doctor", files: with(oneLogin), before: answerWith(mePath, 200, meBody, "Date", ""), want: "the token works\n✓ UI language"},
	{name: "a date that is none", args: "doctor", files: with(oneLogin), before: answerWith(mePath, 200, meBody, "Date", "soon"), want: "the token works\n✓ UI language"},

	{name: "a host that refuses connections, before two that work", args: "doctor", files: with(refusing), code: 1, want: "cannot reach http://127.0.0.1:1"},
	{name: "a slow host", args: "doctor", files: with(twoLogin), env: []string{"YTRACK_TIMEOUT=400ms"}, before: slow("a", time.Minute), code: 1, want: "cannot reach http://{A}: no answer within 400ms (YTRACK_TIMEOUT)"},
	{name: "a host that is slow within the limit", args: "doctor", files: with(twoLogin), env: []string{"YTRACK_TIMEOUT=2s"}, before: slow("a", 900*time.Millisecond), want: "the token works"},
	{name: "an account that is slow", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_TIMEOUT=400ms"}, before: func(w http.ResponseWriter, r *http.Request, s string, n int) bool {
		return r.URL.Path == mePath && slow("a", time.Minute)(w, r, s, n)
	}, code: 1, want: "cannot check the token: no answer within 400ms (YTRACK_TIMEOUT)"},
	{name: "an account that stops halfway", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_TIMEOUT=400ms"}, before: func(w http.ResponseWriter, r *http.Request, s string, n int) bool {
		if r.URL.Path != mePath {
			return false
		}
		_, _ = w.Write([]byte(`{"login":`))
		w.(http.Flusher).Flush()
		slow("a", time.Minute)(w, r, s, n)
		return true
	}, code: 1, want: "cannot check the token: decoding /api/users/me response: context deadline exceeded"},
	{name: "a limit that is none", args: "doctor", files: with(oneLogin), env: []string{"YTRACK_TIMEOUT=soon"}, want: "ignoring YTRACK_TIMEOUT"},
	{name: "a host that is busy at first", args: "doctor", files: with(oneLogin), before: func(w http.ResponseWriter, r *http.Request, s string, n int) bool {
		return n < 3 && answerWith(configPath, 503, "", "Retry-After", "0")(w, r, s, n)
	}, want: "YouTrack Server 2025.3 (build 1)"},
	{name: "a host that is busy for longer than its time", args: "doctor", files: with(oneLogin), before: answerWith(configPath, 503, "", "Retry-After", "20"), want: "version not reported (503 Service Unavailable)"},
}

// broken is a home with everything that --fix repairs.
func broken(name, args string, code int, want string) doctorCase {
	files := with(oneLogin)
	delete(files, zshAt)
	return doctorCase{name: name, args: args, files: files, loose: []string{configAt + "hosts.yml", configAt + "credentials.yml"}, do: skillCopy(".agents/skills", "0.1.0"), code: code, want: want}
}

func (c doctorCase) also(env []string, do ...func(*testing.T, string)) doctorCase {
	c.env = env
	c.do = all(append([]func(*testing.T, string){c.do}, do...)...)
	return c
}

var doctorFixCases = []doctorCase{
	broken("everything, only told", "doctor", 1, "`ytrack doctor --fix` can repair 3 of them."),
	broken("everything", "doctor --fix --yes", 0, "✓ install zsh completion at ~/"),
	broken("everything, as JSON", "doctor --fix --yes --json", 0, `"overall": "warn"`),
	broken("everything, in color", "doctor --fix --yes", 0, "\x1b[32m✓\x1b[0m install").also([]string{"CLICOLOR_FORCE=1"}),
	broken("no terminal to ask on", "doctor --fix", 1, "pass --yes to apply the repairs above"),
	broken("bash", "doctor --fix --yes", 0, "bash completion installed at ~/").also([]string{"SHELL=bash"}),
	broken("fish", "doctor --fix --yes", 0, "fish completion installed at ~/").also([]string{"SHELL=fish"}),
	broken("a completion folder that is closed", "doctor --fix --yes", 0, "X install zsh completion").also(nil, folder(".local/share", 0o500)),
	broken("a completion folder that is a file", "doctor --fix --yes", 0, "X install zsh completion").also([]string{"XDG_DATA_HOME={HOME}/plain"}, func(t *testing.T, home string) {
		t.Helper()
		put(t, filepath.Join(home, "plain"), "x")
	}),
	broken("a skill folder that is closed", "doctor --fix --yes", 0, "X refresh the skill copies").also(nil, mode(".agents/skills", 0o500)),
	{name: "nothing", args: "doctor --fix", files: with(oneLogin), want: "Nothing to repair."},
	{name: "a missing copy", args: "doctor --fix --yes", files: with(oneLogin), do: func(t *testing.T, home string) {
		t.Helper()
		put(t, filepath.Join(home, stateAt, "skills.yml"), "synced: 0.1.0\ndirs:\n    - "+home+"/gone\n")
	}, want: "no agent skill copies recorded"},
}

// doctorGroup is a named list of cases.
type doctorGroup struct {
	name  string
	cases []doctorCase
}

// TestParityDoctor compares the report, the requests and the files left.
func TestParityDoctor(t *testing.T) {
	t.Parallel()
	hosts, _ := doctorHosts()
	compareDoctor(t, doctorGroup{"install", doctorInstallCases}, doctorGroup{"files", doctorFileCases}, doctorGroup{"hosts", hosts}, doctorGroup{"fix", doctorFixCases})
}

// TestParityDoctorSlowHosts does the same with nothing beside it: these hosts
// answer just in time, or just too late.
func TestParityDoctorSlowHosts(t *testing.T) {
	_, slow := doctorHosts()
	if len(slow) < 4 {
		t.Fatalf("only %d cases with a time limit", len(slow))
	}
	compareDoctor(t, doctorGroup{"hosts", slow})
}

// doctorHosts are doctorHostCases, without and with a time limit.
func doctorHosts() (others, limited []doctorCase) {
	for _, c := range doctorHostCases {
		if slices.ContainsFunc(c.env, func(v string) bool { return strings.HasPrefix(v, "YTRACK_TIMEOUT=") }) {
			limited = append(limited, c)
		} else {
			others = append(others, c)
		}
	}
	return others, limited
}

func compareDoctor(t *testing.T, groups ...doctorGroup) {
	t.Helper()
	needsUnix(t)
	if os.Geteuid() == 0 {
		t.Skip("root reads and writes anywhere")
	}
	for _, group := range groups {
		t.Run(group.name, func(t *testing.T) {
			if len(groups) > 1 {
				t.Parallel()
			}
			l := newDoctorLab(t)
			for _, c := range group.cases {
				t.Run(c.name, func(t *testing.T) { l.both(t, c) })
			}
		})
	}
}

// TestParityDoctorTogether checks that hosts are asked at the same time: each
// waits until the other was asked too.
func TestParityDoctorTogether(t *testing.T) {
	t.Parallel()
	needsUnix(t)
	l := newDoctorLab(t)
	c := doctorCase{args: "doctor", files: with(twoLogin), want: "2 logged-in host(s)", before: func(_ http.ResponseWriter, r *http.Request, _ string, n int) bool {
		for range 100 {
			l.mu.Lock()
			met := l.most > 1
			l.mu.Unlock()
			if met || n > 1 {
				break
			}
			select {
			case <-time.After(20 * time.Millisecond):
			case <-r.Context().Done():
			}
		}
		return false
	}}
	for _, golang := range []bool{true, false} {
		o := l.run(t, c, golang)
		if l.most < 2 || o.code != 0 {
			t.Errorf("Go build %v: exit %d, at most %d hosts asked at a time\n%s", golang, o.code, l.most, o.stdout)
		}
	}
}

// TestParityDoctorKeyring compares the builds with a working keyring that
// holds the token, and with one that does not have it.
func TestParityDoctorKeyring(t *testing.T) {
	needsUnix(t)
	if runtime.GOOS != "linux" {
		t.Skip("only Linux has a private keyring")
	}
	bus := privateKeyring(t)
	l := newDoctorLab(t)
	login := exec.CommandContext(t.Context(), builds(t).golang, "auth", "login", "--host", "http://"+l.a.Key(), "--with-token")
	home := t.TempDir()
	login.Dir, login.Stdin = home, strings.NewReader(l.a.Token)
	login.Env = []string{"HOME=" + home, "XDG_RUNTIME_DIR=" + home, "DBUS_SESSION_BUS_ADDRESS=" + bus, "YTRACK_NO_UPDATE_NOTIFIER=1"}
	if out, err := login.CombinedOutput(); err != nil {
		t.Fatalf("%v\n%s", err, out)
	}
	yaml := strings.ReplaceAll(twoLogin, "file", "keyring")
	files := map[string]string{configAt + "hosts.yml": strings.Split(yaml, "  \"{B}\"")[0], zshAt: "x"}
	env := []string{"DBUS_SESSION_BUS_ADDRESS=" + bus}
	for _, c := range []doctorCase{
		{name: "healthy", args: "doctor", want: "18 checks: 18 passed, 0 warning(s), 0 failed"},
		{name: "healthy, as JSON", args: "doctor --json", want: `"overall": "pass"`},
		{name: "a host without a token", args: "doctor", files: map[string]string{configAt + "hosts.yml": yaml, zshAt: "x"}, code: 1, want: "no token stored\n  fix: ytrack auth login --host {B}"},
	} {
		if c.files == nil {
			c.files = files
		}
		c.env = env
		t.Run(c.name, func(t *testing.T) { l.both(t, c) })
	}
}

// TestParityDoctorTerminal compares colors and the question on a terminal.
func TestParityDoctorTerminal(t *testing.T) {
	t.Parallel()
	needsUnix(t)
	l := newDoctorLab(t)
	for _, c := range []struct {
		doctorCase
		input string
	}{
		{broken("the report", "doctor", 1, "\x1b[33m!\x1b[0m"), ""},
		{broken("the report as JSON", "doctor --json", 1, "{"), ""},
		{broken("yes", "doctor --fix", 0, "Apply 3 repair(s)?"), "y\n"},
		{broken("no", "doctor --fix", 2, "cancelled"), "n\n"},
		{broken("Enter", "doctor --fix", 2, "cancelled"), "\n"},
		{broken("the end of the input", "doctor --fix", 2, "cancelled"), "\x04"},
		{broken("yes in the flags", "doctor --fix --yes", 0, "Repairs:"), ""},
	} {
		t.Run(c.name, func(t *testing.T) {
			var got [2]outcome
			for i, golang := range []bool{false, true} {
				home, exe := l.home(t, c.doctorCase, golang)
				sentA, sentB := len(l.a.Requests()), len(l.b.Requests())
				// script and stty come from the real PATH; the build gets its own.
				env := append(l.env(home, exe, nil), "PATH="+os.Getenv("PATH"))
				args := append([]string{"-c", `cd "$HOME"; PATH="$0"; SHELL=/bin/zsh; export PATH SHELL; exec "$@"`, filepath.Dir(exe), exe}, strings.Fields(c.args)...)
				got[i] = l.left(t, onTerminal(t, "/bin/sh", 100, c.input, append(env, "SHELL=/bin/sh"), args), home, exe, sentA, sentB)
			}
			compare(t, got[0], got[1])
			if got[1].code != c.code || !strings.Contains(got[1].stdout, c.want) {
				t.Errorf("exit %d, want %d with %q\n%s", got[1].code, c.code, c.want, got[1].stdout)
			}
		})
	}
}

// TestParityDoctorFeedback compares the issue about a failing setup whose
// hosts are asked, and looks for names that only the hosts told.
func TestParityDoctorFeedback(t *testing.T) {
	t.Parallel()
	needsUnix(t)
	l := newDoctorLab(t)
	args := "feedback --dry-run --title it_fails_for_zquill --actual Zoe_Quill_at_{A}_and_{B}_from_10.1.2.3"
	for _, c := range []doctorCase{
		{name: "a rejected token", files: with(twoLogin, configAt+"credentials.yml", "\"{A}\": \"{TOKEN}\"\n\"{B}\": perm-wrong\n"), want: "the token is rejected"},
		{name: "a German account", files: with(oneLogin), before: answerWith(localePath, 200, `{"locale":{"locale":"de_DE","name":"Deutsch"}}`), want: "Deutsch"},
		{name: "a host that refuses", files: with(refusing), want: "cannot reach"},
		{name: "every other problem", files: with(oneLogin, stateAt+"state.yml", state("9.9.9", upgradeFailed)), loose: []string{configAt + "credentials.yml"}, do: skillCopy(".agents/skills", "0.1.0"), want: "chmod 600"},
	} {
		c.args = args
		t.Run(c.name, func(t *testing.T) {
			got := l.both(t, c)
			text := strings.ToLower(got.stdout)
			for _, private := range []string{"zquill", "quill", "jdoe", "perm-", "10.1.2.3", "127.0.0.1", "home/", l.a.Key(), l.b.Key()} {
				if strings.Contains(text, private) {
					t.Errorf("the issue contains %q:\n%s", private, got.stdout)
				}
			}
		})
	}
}
