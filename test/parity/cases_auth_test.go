package parity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io/fs"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// authCases are the parity cases of `ytrack auth` that never reach a
// keyring: TestParity gives every command $YTRACK_TOKEN but not a bus of its
// own. The rest are in authFlows.
var authCases = [][]string{
	{"auth", "--help"},
	{"auth", "nope"},
	{"auth", "login", "--help"},
	{"auth", "login"},
	{"auth", "login", "extra"},
	{"auth", "login", "--web"},
	{"auth", "login", "--with-token"},
	{"auth", "login", "--bogus"},
	{"auth", "login", "--host", "ftp://x"},
	{"auth", "login", "--host", "https://u:p@acme.example"},
	{"auth", "login", "--host", "a b"},
	{"auth", "login", "--host", "a_b.example"},
	{"auth", "login", "--host", "-a.example"},
	{"auth", "login", "--host", "a.example:x"},
	{"auth", "login", "--host", "https://"},
	{"auth", "logout", "--help"},
	{"auth", "logout", "extra"},
	{"auth", "status", "--help"},
	{"auth", "status", "extra"},
	{"auth", "status", "--host", "ftp://x"},
	{"auth", "status", "--json", "active,fullName,login,paths,resolvedBy,state,storage,token,tokenSource,matchedPath,error"},
	{"auth", "status", "--json", "nope"},
	{"auth", "status", "--json"},
	{"auth", "status", "--jq", ".", "--template", "x"},
	{"auth", "switch"},
	{"auth", "switch", "extra"},
	{"auth", "token"},
	{"auth", "token", "extra"},
	{"auth", "paths"},
	{"auth", "paths", "--help"},
	{"auth", "paths", "extra"},
	{"auth", "paths", "--add", "/w/**"},
	{"auth", "paths", "add"},
	{"auth", "paths", "add", "/w/**"},
	{"auth", "paths", "remove"},
	{"auth", "paths", "remove", "/w/**"},
}

// step is one command of a flow. {A}, {B} and {TOKEN} in its words and its
// standard input stand for the two servers' keys and the first one's token.
type step struct {
	args  []string
	stdin string
	env   []string
	// dir is the working directory below the home directory.
	dir string
	// looseErr is set when the two builds word stderr differently by design.
	looseErr bool
}

func ytrack(words ...string) step { return step{args: words} }

func (s step) in(dir string) step        { s.dir = dir; return s }
func (s step) with(env ...string) step   { s.env = env; return s }
func (s step) reading(stdin string) step { s.stdin = stdin; return s }
func (s step) anyStderr() step           { s.looseErr = true; return s }
func login(host string, f ...string) step {
	return ytrack(append([]string{"auth", "login", "--host", host, "--with-token"}, f...)...).reading("{TOKEN}\n")
}

const twoHosts = `default_host: "{A}"
hosts:
  "{A}":
    url: http://{A}
    user: jdoe
    storage: file
    paths: [~/work/**, "~/work/a: b/*"]
  "{B}":
    url: http://{B}
    user: "123"
    auth: token
    storage: file
`

const twoTokens = `"{A}": "{TOKEN}"
"{B}": perm-wrong
`

// oddStrings holds what YAML would misread without quotes.
const oddStrings = `default_host: a.example
hosts:
  a.example:
    url: https://a.example
    user: "1:30"
    auth: "0x1f"
    storage: "2001-01-02"
    paths: ["/x: y", "/a #b", "/q'\"\\", " /lead", "/ñ/😀", "/tab\there", "/end:", "-", "- x", "no", "~", "1e3", "007", ".5", "*x", "@y", "%z", "[b]", "a, b"]
  "[::1]:8080": {url: "http://[::1]:8080", user: yes}
  b.example: {url: https://b.example}
`

// authFlows are sequences of commands over one config directory. Both builds
// start from the same files and must print, send and leave the same.
var authFlows = []struct {
	name  string
	files map[string]string
	steps []step
}{
	{name: "log in to a file, use it, log out", steps: []step{
		login("http://{A}", "--insecure-storage"),
		ytrack("auth", "status"),
		ytrack("auth", "token"),
		login("http://{B}/", "--insecure-storage"),
		ytrack("auth", "status", "--json", "host,url,active,resolvedBy,login,storage,tokenSource,state,error"),
		ytrack("auth", "logout"),
		ytrack("auth", "logout", "--host", "{B}"),
		ytrack("auth", "status"),
	}},
	{name: "no keyring", steps: []step{
		login("http://{A}"),
		ytrack("auth", "token", "--host", "{A}"),
		ytrack("auth", "status").with("YTRACK_HOST=http://{A}", "YTRACK_TOKEN={TOKEN}"),
		ytrack("auth", "logout", "--host", "{A}"),
		ytrack("auth", "logout"),
		ytrack("auth", "switch"),
		ytrack("auth", "status"),
	}},
	{name: "a rejected token and a server that is not there", steps: []step{
		login("http://{A}").reading("perm-wrong"),
		login("http://127.0.0.1:1").anyStderr(),
		login("http://{A}").reading(" \n"),
	}},
	{name: "a saved token that wins over nothing", files: map[string]string{"hosts.yml": twoHosts, "credentials.yml": twoTokens}, steps: []step{
		ytrack("auth", "status"),
		ytrack("auth", "status", "--host", "{A}"),
		ytrack("auth", "status", "--json", "host,paths,token,state,error"),
		ytrack("auth", "status").with("YTRACK_TOKEN=perm-env"),
		ytrack("auth", "status").with("YTRACK_HOST={B}"),
		// Without "error": how a refused connection reads is the transport's.
		ytrack("auth", "status", "--json", "host,active,resolvedBy,token,tokenSource,state").with("YTRACK_HOST=http://127.0.0.1:1", "YTRACK_TOKEN=perm-env"),
		login("http://{A}", "--insecure-storage").with("YTRACK_TOKEN=perm-env"),
		ytrack("auth", "logout").with("YTRACK_TOKEN=perm-env"),
	}},
	{name: "folders", files: map[string]string{"hosts.yml": twoHosts, "credentials.yml": twoTokens}, steps: []step{
		ytrack("auth", "paths"),
		ytrack("auth", "paths", "--json", "paths,host"),
		ytrack("auth", "paths", "--host", "{B}"),
		ytrack("auth", "paths", "--host", "nope.example"),
		ytrack("auth", "paths", "add", "/w/**"),
		ytrack("auth", "paths", "add", "~/work/deep/**", "/w/**", "/w/**", "--host", "{B}"),
		ytrack("auth", "status").in("work/deep/er"),
		ytrack("auth", "status").in("work"),
		ytrack("issue", "list", "--json", "id").in("work/deep"),
		ytrack("auth", "paths", "remove", "/w/**", "/none", "--host", "{B}"),
		ytrack("auth", "paths", "--host", "{B}", "--add", "/n/*", "--remove", "~/work/deep/**", "--json", "paths"),
		ytrack("auth", "paths", "add", "relative/**", "--host", "{B}"),
		ytrack("auth", "paths", "add", "/a?", "--host", "{B}"),
		ytrack("auth", "paths", "add", "", "--host", "{B}"),
		ytrack("auth", "paths", "add", "!x", "--host", "{B}"),
	}},
	{name: "a linked worktree outside the folder of its main checkout", files: map[string]string{
		"hosts.yml": twoHosts + "    paths: [~/repo/**]\n", "credentials.yml": twoTokens,
		"../repo/.git/worktrees/wt/commondir": "../..\n", "../tree/.git": "gitdir: ../repo/.git/worktrees/wt\n",
		"../tree/sub/file": "", "../module/.git": "gitdir: ../repo/.git/modules/m\n", "../repo/.git/modules/m/HEAD": "",
	}, steps: []step{
		ytrack("auth", "status", "--json", "host,active,resolvedBy,matchedPath").in("tree"),
		ytrack("auth", "status", "--json", "host,active,resolvedBy,matchedPath").in("tree/sub"),
		ytrack("auth", "status", "--json", "host,active,resolvedBy,matchedPath").in("module"),
		ytrack("auth", "status", "--json", "host,active,resolvedBy,matchedPath").in("repo"),
	}},
	{name: "switch", files: map[string]string{"hosts.yml": twoHosts, "config.yml": "browser: 'x y'\ncheck_update: false\ntimezone: America/Santiago\n"}, steps: []step{
		ytrack("auth", "switch"),
		ytrack("auth", "switch", "--host", "nope.example"),
		ytrack("auth", "switch", "--host", "ftp://x"),
		ytrack("auth", "switch", "--host", "{B}"),
	}},
	{name: "strings YAML would misread", files: map[string]string{"hosts.yml": oddStrings}, steps: []step{
		ytrack("auth", "switch", "--host", "b.example"),
		ytrack("auth", "paths", "--json", "host,paths"),
	}},
	{name: "https to http", files: map[string]string{"hosts.yml": "hosts:\n  \"{A}\": {url: \"https://{A}\"}\n"}, steps: []step{
		login("http://{A}", "--insecure-storage"),
		login("http://{A}", "--insecure-storage", "--allow-insecure-http"),
	}},
	{name: "a trace without the token", files: map[string]string{"hosts.yml": twoHosts, "credentials.yml": twoTokens}, steps: []step{
		ytrack("auth", "status", "--debug").anyStderr(),
		login("http://{A}", "--insecure-storage", "--debug").anyStderr(),
	}},
}

// authEnv is where the auth tests run a binary: two servers and a home
// directory of its own.
type authEnv struct {
	a, b *cmdtest.FakeYouTrack
	home string
	// bus is the D-Bus address. It is always set: without one, both builds
	// fall back to the user's own bus, and so to their keyring.
	bus string
}

func newAuthEnv(t *testing.T, a, b *cmdtest.FakeYouTrack, bus string) authEnv {
	t.Helper()
	home, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(home, "work", "deep", "er"), 0o700); err != nil {
		t.Fatal(err)
	}
	return authEnv{a: a, b: b, home: home, bus: bus}
}

func (e authEnv) fill(s string) string {
	return strings.NewReplacer("{A}", e.a.Key(), "{B}", e.b.Key(), "{TOKEN}", e.a.Token).Replace(s)
}

func (e authEnv) config() string { return filepath.Join(e.home, "config") }

func (e authEnv) run(t *testing.T, bin string, s step) outcome {
	t.Helper()
	sentA, sentB := len(e.a.Requests()), len(e.b.Requests())
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	args := make([]string, len(s.args))
	for i, a := range s.args {
		args[i] = e.fill(a)
	}
	cmd := exec.CommandContext(ctx, bin, args...)
	cmd.Dir = filepath.Join(e.home, s.dir)
	cmd.Env = append(osEnv(),
		"HOME="+e.home, "PWD="+cmd.Dir, "PATH="+os.Getenv("PATH"), "TZ=UTC",
		"DBUS_SESSION_BUS_ADDRESS="+e.bus, "XDG_RUNTIME_DIR="+e.home,
		"YTRACK_CONFIG_DIR="+e.config(), "YTRACK_CACHE_DIR="+filepath.Join(e.home, "cache"),
		"YTRACK_NO_UPDATE_NOTIFIER=1",
	)
	if runtime.GOOS == "darwin" && os.Getenv(osKeyring) != "" {
		// security(1) finds the login keychain through HOME.
		cmd.Env = append(cmd.Env, "HOME="+os.Getenv("HOME"))
	}
	for _, v := range s.env {
		cmd.Env = append(cmd.Env, e.fill(v))
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = strings.NewReader(e.fill(s.stdin)), &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	clean := func(s string) string { return strings.ReplaceAll(s, e.home, "HOME") }
	o := outcome{stdout: clean(stdout.String()), stderr: clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
	for _, r := range append(e.a.Requests()[sentA:], e.b.Requests()[sentB:]...) {
		o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s %s", r.Method, r.Path, r.RawQuery, r.Header.Get("Authorization"), r.Body))
	}
	for _, secret := range []string{e.a.Token, e.b.Token, "perm-wrong", "perm-env"} {
		if strings.Contains(o.stderr, secret) || (strings.Contains(o.stdout, secret) && args[1] != "token") {
			t.Errorf("%s %v printed the token", filepath.Base(bin), args)
		}
	}
	return o
}

// files is every file in the config directory with its mode and content.
func (e authEnv) files(t *testing.T) string {
	t.Helper()
	var b strings.Builder
	err := filepath.WalkDir(e.config(), func(p string, d fs.DirEntry, err error) error {
		if errors.Is(err, fs.ErrNotExist) {
			return nil
		}
		if err != nil {
			return err
		}
		fi, err := d.Info()
		if err != nil {
			return err
		}
		fmt.Fprintf(&b, "== %s %s\n", strings.TrimPrefix(p, e.home), fi.Mode())
		if d.IsDir() {
			return nil
		}
		text, err := os.ReadFile(p)
		b.Write(text)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	return b.String()
}

func twoServers(t *testing.T) (a, b *cmdtest.FakeYouTrack) {
	t.Helper()
	a, b = cmdtest.NewFakeYouTrack(t, ""), cmdtest.NewFakeYouTrack(t, "")
	b.Token = "perm-d29yaw==.d29yaw==.w0rkT0k3nValue"
	return a, b
}

// binaries returns PARITY_GO and the ports by name, or skips the test.
func binaries(t *testing.T) (goBin string, ports map[string]string) {
	t.Helper()
	goBin = os.Getenv("PARITY_GO")
	if goBin == "" || os.Getenv("PARITY_PORTS") == "" {
		t.Skip("set PARITY_GO=<path> and PARITY_PORTS=<name>=<path>,...")
	}
	ports = map[string]string{}
	for port := range strings.SplitSeq(os.Getenv("PARITY_PORTS"), ",") {
		name, bin, _ := strings.Cut(port, "=")
		ports[name] = bin
	}
	return goBin, ports
}

// compareFlow runs steps with both builds, each in its own home directory
// that starts with files, and compares each step and the files it leaves.
func compareFlow(t *testing.T, goBin, bin, bus string, files map[string]string, steps []step) {
	t.Helper()
	a, b := twoServers(t)
	ours, theirs := newAuthEnv(t, a, b, bus), newAuthEnv(t, a, b, bus)
	for _, e := range []authEnv{ours, theirs} {
		if err := os.MkdirAll(e.config(), 0o700); err != nil {
			t.Fatal(err)
		}
		for name, text := range files {
			file := filepath.Join(e.config(), name)
			if err := os.MkdirAll(filepath.Dir(file), 0o700); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(file, []byte(e.fill(text)), 0o600); err != nil {
				t.Fatal(err)
			}
		}
	}
	for i, s := range steps {
		t.Run(fmt.Sprintf("%d %s", i+1, strings.Join(s.args, " ")), func(t *testing.T) {
			want, got := theirs.run(t, goBin, s), ours.run(t, bin, s)
			if s.looseErr {
				got.stderr, want.stderr = "", ""
			}
			compare(t, got, want)
			if g, w := ours.files(t), theirs.files(t); g != w {
				t.Errorf("files:\n%s\nwant:\n%s", g, w)
			}
		})
	}
}

// TestAuthParity runs authFlows with both builds, without a keyring.
func TestAuthParity(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	for name, bin := range ports {
		for _, f := range authFlows {
			t.Run(name+"/"+f.name, func(t *testing.T) {
				t.Parallel()
				compareFlow(t, goBin, bin, "unix:path=/nonexistent/bus", f.files, f.steps)
			})
		}
	}
}

// TestAuthBrokenKeyring compares the builds on a bus without a Secret
// Service and on one that never answers.
func TestAuthBrokenKeyring(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	if runtime.GOOS != "linux" {
		t.Skip("the Secret Service is Linux's keyring")
	}
	silent := filepath.Join(t.TempDir(), "bus")
	l, err := (&net.ListenConfig{}).Listen(t.Context(), "unix", silent)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = l.Close() }()
	hosts := map[string]string{"hosts.yml": twoHosts}
	for name, bin := range ports {
		t.Run(name+"/no service", func(t *testing.T) {
			compareFlow(t, goBin, bin, privateBus(t), hosts, []step{
				ytrack("auth", "status"), login("http://{A}"), ytrack("auth", "logout"),
			})
		})
		t.Run(name+"/no answer", func(t *testing.T) {
			compareFlow(t, goBin, bin, "unix:path="+silent, hosts, []step{ytrack("auth", "token")})
		})
	}
}

// osKeyring allows TestAuthKeyring to use the machine's own keyring on macOS
// and Windows, which have no private one. For CI: its machines are thrown away.
const osKeyring = "PARITY_OS_KEYRING"

// TestAuthKeyring stores a token with one build and reads, replaces and
// removes it with the other: on Linux in a gnome-keyring of its own, elsewhere
// in the machine's keyring when PARITY_OS_KEYRING is set.
func TestAuthKeyring(t *testing.T) {
	goBin, ports := binaries(t)
	bus := privateKeyring(t)
	for name, bin := range ports {
		for _, dir := range []struct{ name, writer, reader string }{
			{"go to " + name, goBin, bin}, {name + " to go", bin, goBin}, {name + " alone", bin, bin},
		} {
			t.Run(dir.name, func(t *testing.T) {
				a, b := twoServers(t)
				e := newAuthEnv(t, a, b, bus)
				expect := func(bin string, code int, stdout string, s step) {
					t.Helper()
					o := e.run(t, bin, s)
					if o.code != code || !strings.Contains(o.stdout, stdout) {
						t.Fatalf("%s %v: exit %d, want %d\n%s%s\nwant %q", bin, s.args, o.code, code, o.stdout, o.stderr, stdout)
					}
				}
				first := a.Token
				expect(dir.writer, 0, "", login("http://{A}"))
				if strings.Contains(e.files(t), first) || !strings.Contains(e.files(t), "storage: keyring") {
					t.Fatalf("the token is not only in the keyring:\n%s", e.files(t))
				}
				expect(dir.reader, 0, "(from keyring)", ytrack("auth", "status"))
				expect(dir.reader, 0, first+"\n", ytrack("auth", "token"))

				// Replacing it leaves one entry, which both builds read.
				a.Token = "perm-bmV3.bmV3.n3wT0k3nValue"
				expect(dir.reader, 0, "", login("http://{A}"))
				expect(dir.writer, 0, a.Token+"\n", ytrack("auth", "token"))
				expect(dir.reader, 0, "", ytrack("auth", "logout"))
				expect(dir.writer, 4, "", ytrack("auth", "token", "--host", "{A}"))
			})
		}
		t.Run(name+" flow", func(t *testing.T) {
			// One keyring for both builds, so each step undoes itself.
			for _, bin := range []string{goBin, bin} {
				a, b := twoServers(t)
				e := newAuthEnv(t, a, b, bus)
				for _, s := range []step{
					login("http://{A}", "--insecure-storage"), login("http://{A}"),
					ytrack("auth", "status"), ytrack("auth", "logout"),
				} {
					if o := e.run(t, bin, s); o.code != 0 {
						t.Fatalf("%s %v: exit %d\n%s", bin, s.args, o.code, o.stderr)
					}
					if s.args[1] == "status" && strings.Contains(e.files(t), a.Token) {
						t.Error("a keyring login left the plain-text token")
					}
				}
			}
		})
	}
}

// TestAuthPrompts answers the questions on a pseudo-terminal, which script(1)
// makes. It compares exit codes, requests and files but not the screen: the
// terminal may echo what was typed before a question was asked.
func TestAuthPrompts(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	if _, err := exec.LookPath("script"); err != nil || runtime.GOOS != "linux" {
		t.Skip("needs util-linux's script")
	}
	for name, bin := range ports {
		for _, c := range []struct {
			name, cmd, input string
			code             int
			left             string // {2} is the second host in the list
		}{
			{"login", "auth login --insecure-storage", "http://{A}\n{TOKEN}\n", 0, "user: jdoe"},
			{"login without an answer", "auth login", "\x04", 2, ""},
			{"switch", "auth switch", "9\n2\n", 0, "default_host: {2}\n"},
			{"switch without an answer", "auth switch", "\x04", 2, ""},
		} {
			t.Run(name+"/"+c.name, func(t *testing.T) {
				a, b := twoServers(t)
				first, second := min(a.Key(), b.Key()), max(a.Key(), b.Key())
				left := strings.ReplaceAll(c.left, "{2}", second)
				var got [2]string
				for i, bin := range []string{goBin, bin} {
					e := newAuthEnv(t, a, b, "unix:path=/nonexistent/bus")
					if err := os.MkdirAll(e.config(), 0o700); err != nil {
						t.Fatal(err)
					}
					if strings.HasPrefix(c.cmd, "auth switch") {
						text := e.fill(strings.Replace(twoHosts, `default_host: "{A}"`, `default_host: "`+first+`"`, 1))
						if err := os.WriteFile(filepath.Join(e.config(), "hosts.yml"), []byte(text), 0o600); err != nil {
							t.Fatal(err)
						}
					}
					o := e.runTyped(t, bin, c.cmd, c.input)
					files := e.files(t)
					if o.code != c.code || !strings.Contains(files, left) {
						t.Fatalf("%s: exit %d, want %d\n%s\n%s\nwant %q", bin, o.code, c.code, o.stdout, files, left)
					}
					if c.code == 2 && !strings.Contains(o.stdout, "cancelled") {
						t.Errorf("%s does not say cancelled:\n%s", bin, o.stdout)
					}
					got[i] = strings.Join(o.requests, "\n") + "\n" + files
				}
				if got[0] != got[1] {
					t.Errorf("requests and files:\n%s\nwant:\n%s", got[1], got[0])
				}
			})
		}
	}
}

// runTyped runs a command on a pseudo-terminal and types input.
func (e authEnv) runTyped(t *testing.T, bin, command, input string) outcome {
	t.Helper()
	sent := len(e.a.Requests())
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "script", "-qec", "'"+bin+"' "+command, os.DevNull)
	cmd.Dir = e.home
	cmd.Env = []string{
		"HOME=" + e.home, "PATH=" + os.Getenv("PATH"), "TERM=dumb", "SHELL=/bin/sh",
		"DBUS_SESSION_BUS_ADDRESS=" + e.bus, "XDG_RUNTIME_DIR=" + e.home, "YTRACK_BROWSER=true",
		"YTRACK_CONFIG_DIR=" + e.config(), "YTRACK_NO_UPDATE_NOTIFIER=1",
	}
	cmd.Stdin = strings.NewReader(e.fill(input))
	out, err := cmd.CombinedOutput()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	o := outcome{stdout: string(out), code: cmd.ProcessState.ExitCode()}
	for _, r := range e.a.Requests()[sent:] {
		o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s", r.Method, r.Path, r.RawQuery, r.Header.Get("Accept")))
	}
	return o
}

// privateBus starts a D-Bus daemon that nobody else uses and that starts no
// services, so nothing on it can lead to the user's keyring.
func privateBus(t *testing.T) string {
	t.Helper()
	if _, err := exec.LookPath("dbus-daemon"); err != nil {
		t.Skip("dbus-daemon is not installed")
	}
	// Socket paths are limited to about 100 bytes, less than t.TempDir can take.
	dir, err := os.MkdirTemp("", "yt-bus")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	address, conf := "unix:path="+filepath.Join(dir, "bus"), filepath.Join(dir, "bus.conf")
	text := `<busconfig><type>session</type><listen>` + address + `</listen><auth>EXTERNAL</auth>
<policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>`
	if err := os.WriteFile(conf, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
	start(t, dir, "", nil, "dbus-daemon", "--nofork", "--config-file="+conf)
	waitFor(t, "the bus", func() bool {
		_, err := os.Stat(filepath.Join(dir, "bus"))
		return err == nil
	})
	return address
}

// privateKeyring starts gnome-keyring on a private bus, with its files in a
// directory of its own, and returns the bus address.
func privateKeyring(t *testing.T) string {
	t.Helper()
	return startKeyring(t, true)
}

// startKeyring is privateKeyring, or without login a gnome-keyring that has
// only its session collection.
func startKeyring(t *testing.T, login bool) string {
	t.Helper()
	if runtime.GOOS != "linux" {
		if os.Getenv(osKeyring) == "" {
			t.Skip("set PARITY_OS_KEYRING=1 to use this machine's keyring")
		}
		return ""
	}
	for _, tool := range []string{"gnome-keyring-daemon", "dbus-send"} {
		if _, err := exec.LookPath(tool); err != nil {
			t.Skip(tool + " is not installed")
		}
	}
	bus := privateBus(t)
	home, err := os.MkdirTemp("", "yt-key")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(home) })
	env := []string{"DBUS_SESSION_BUS_ADDRESS=" + bus, "XDG_RUNTIME_DIR=" + home, "XDG_DATA_HOME=" + home}
	// --unlock creates the login collection with the password on stdin.
	args, collection := []string{"--foreground", "--components=secrets"}, "session"
	if login {
		args, collection = append(args, "--unlock"), "login"
	}
	start(t, home, "test", env, "gnome-keyring-daemon", args...)
	waitFor(t, "the "+collection+" collection", func() bool {
		cmd := exec.CommandContext(t.Context(), "dbus-send", "--bus="+bus, "--print-reply", "--reply-timeout=1000", "--dest=org.freedesktop.secrets",
			"/org/freedesktop/secrets", "org.freedesktop.DBus.Properties.Get",
			"string:org.freedesktop.Secret.Service", "string:Collections")
		cmd.Env = append([]string{"PATH=" + os.Getenv("PATH"), "HOME=" + home}, env...)
		out, err := cmd.Output()
		return err == nil && strings.Contains(string(out), "/collection/"+collection)
	})
	return bus
}

// start runs a daemon until the test ends, with none of the user's
// environment but PATH.
func start(t *testing.T, home, stdin string, env []string, name string, args ...string) {
	t.Helper()
	cmd := exec.Command(name, args...) //nolint:noctx // a daemon the test names and stops
	cmd.Dir = home
	cmd.Env = append([]string{"PATH=" + os.Getenv("PATH"), "HOME=" + home}, env...)
	cmd.Stdin = strings.NewReader(stdin)
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
	})
}

func waitFor(t *testing.T, what string, ready func() bool) {
	t.Helper()
	for range 400 {
		if ready() {
			return
		}
		time.Sleep(50 * time.Millisecond)
	}
	t.Fatalf("%s did not start", what)
}
