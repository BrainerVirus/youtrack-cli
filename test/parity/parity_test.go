package parity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// listCases are command lines that change nothing on the server.
var listCases = [][]string{
	{"issue", "list"},
	{"issue", "ls"},
	{"--no-color", "issue", "list", "--all"},
	{"issue", "list", "-q", "for: me", "-L", "1"},
	{"issue", "list", "--limit=0", "--project", "NSR", "--sort", "updated desc"},
	{"issue", "list", "--assignee", "me", "--state", "In Progress"},
	{"issue", "list", "--assignee", "nobody"},
	{"issue", "list", "--state", "a{b"},
	{"issue", "list", "--sort", "desc"},
	{"issue", "list", "--limit", "-1"},
	{"issue", "list", "-q", "Priority: a=b,c%d"},
	{"issue", "list", "-q", "bad: {"},
	{"issue", "list", "--limit", "x"},
	{"issue", "list", "extra"},
	{"issue", "list", "--json", "idReadable,summary"},
	{"issue", "list", "--json", "id,idReadable,summary,description,project,state,priority,assignee,reporter,created,updated,resolved,tags,url,customFields"},
	{"issue", "list", "--json", "customFields", "--all"},
	{"issue", "list", "--json", "nope"},
	{"issue", "list", "--json"},
	{"issue", "list", "--jq", ".", "--template", "x"},
	{"issue", "list", "--json", "id", "-q", ".[].id"},
	{"issue", "list", "--help"},
	{"issue", "list", "-h"},
	{"issue", "--help"},
	{"issue"},
	{"--help"},
	{},
	{"auth"},
	{"work-item", "add", "--help"},
	{"issue", "list", "--bogus"},
	{"issue", "list", "--quer", "x"},
	{"issue", "list", "-Z"},
	{"isue", "list"},
	{"issue", "search"},
	{"comments", "list"},
	{"issue", "list", "--debug=maybe"},
}

type outcome struct {
	stdout, stderr string
	code           int
	requests       []string
}

// few is how many of n random inputs to try: all on Linux, a fifth elsewhere,
// where the same code reads them and a program takes several times as long to start.
func few(n int) int {
	if runtime.GOOS == "linux" {
		return n
	}
	return n / 5
}

// osEnv is what a program needs to run on Windows at all; empty elsewhere.
func osEnv() []string {
	var env []string
	if runtime.GOOS == "windows" {
		for _, k := range []string{"APPDATA", "LOCALAPPDATA", "PATHEXT", "SYSTEMROOT", "TEMP", "TMP", "USERPROFILE"} {
			env = append(env, k+"="+os.Getenv(k))
		}
	}
	return env
}

// output is what a command that needs no server prints, run in an empty home. In
// the real one, a release build brings the skill copies of whoever runs the
// tests to its own version.
func output(t *testing.T, bin string, args ...string) ([]byte, error) {
	t.Helper()
	home := t.TempDir()
	cmd := exec.CommandContext(t.Context(), bin, args...)
	cmd.Env = append(osEnv(), "HOME="+home, "USERPROFILE="+home, "XDG_STATE_HOME="+home, "PATH="+os.Getenv("PATH"), "YTRACK_NO_UPDATE_NOTIFIER=1")
	return cmd.Output()
}

// run executes one binary against its own fake server, on loopback and with
// an empty config directory, so neither run can see the other's state.
func run(t *testing.T, bin string, args []string) outcome {
	t.Helper()
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	yt.SeedSampleProjects()
	yt.SeedSampleWorkItems()
	yt.SeedSampleAttachments()
	yt.SeedSampleHistory()
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, args...)
	cmd.Dir = t.TempDir()
	cmd.Env = append(osEnv(),
		"HOME="+t.TempDir(), "XDG_STATE_HOME="+t.TempDir(), "PATH="+os.Getenv("PATH"), "TZ=UTC",
		"YTRACK_CONFIG_DIR="+t.TempDir(), "YTRACK_CACHE_DIR="+t.TempDir(),
		"YTRACK_HOST="+yt.URL(), "YTRACK_TOKEN="+yt.Token, "YTRACK_NO_UPDATE_NOTIFIER=1",
	)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	clean := func(s string) string { return strings.ReplaceAll(s, yt.URL(), "http://fake") }
	o := outcome{stdout: clean(stdout.String()), stderr: clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
	for _, r := range yt.Requests() {
		o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s", r.Method, r.Path, r.RawQuery, r.Body))
	}
	return o
}

// TestParity compares each port in PARITY_PORTS (name=path, comma-separated)
// with the Go binary PARITY_GO on output, exit code and the requests it sends.
// It is skipped without them.
func TestParity(t *testing.T) {
	t.Parallel()
	goBin, ports := os.Getenv("PARITY_GO"), os.Getenv("PARITY_PORTS")
	if goBin == "" || ports == "" {
		t.Skip("set PARITY_GO=<path> and PARITY_PORTS=<name>=<path>,...")
	}
	for _, args := range slices.Concat(listCases, apiCases, authCases, completionCases, doctorCases, readCases, skillCases, upgradeCases, workCases, writeCases) {
		for port := range strings.SplitSeq(ports, ",") {
			name, bin, _ := strings.Cut(port, "=")
			t.Run(name+"/"+strings.Join(args, " "), func(t *testing.T) {
				t.Parallel()
				compare(t, run(t, bin, args), run(t, goBin, args))
			})
		}
	}
}

func compare(t *testing.T, got, want outcome) {
	t.Helper()
	if got.code != want.code {
		t.Errorf("exit code %d, want %d", got.code, want.code)
	}
	for _, c := range [][3]string{
		{"stdout", got.stdout, want.stdout},
		{"stderr", got.stderr, want.stderr},
		{"requests", strings.Join(got.requests, "\n"), strings.Join(want.requests, "\n")},
	} {
		if c[1] != c[2] {
			t.Errorf("%s:\n%s\nwant:\n%s", c[0], clip(c[1]), clip(c[2]))
		}
	}
}

func clip(s string) string {
	if len(s) > 700 {
		return s[:700] + "..."
	}
	return s
}
