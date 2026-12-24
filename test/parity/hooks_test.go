package parity

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/root"
)

// hooks is what a run did besides the command's own work.
type hooks struct {
	checked   bool // recorded a release check
	asked     bool // asked GitHub, itself or through the refresh it left running
	refreshed bool // brought an old copy of the agent skill up to date
}

// TestParityHooks runs every command with 0 to 4 arguments, with and without
// --json, from an empty state. The skill refresh and the release check must
// start in both builds or in neither: cobra starts them only once a command
// accepted its arguments. Nothing leaves the machine: requests to GitHub reach a
// proxy here that refuses them, and YouTrack is a server that knows nothing.
func TestParityHooks(t *testing.T) {
	t.Parallel()
	b := builds(t)
	var asked sync.Map
	proxy := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked.Store(r.Header.Get("Proxy-Authorization"), true)
		w.WriteHeader(http.StatusForbidden)
	}))
	defer proxy.Close()
	yt := httptest.NewServer(http.NotFoundHandler())
	defer yt.Close()

	// A copy of the skill as an older release left it, in no registry.
	old := t.TempDir()
	skill := filepath.Join(old, ".claude", "skills")
	install := exec.CommandContext(t.Context(), b.golang, "skill", "install", "--dir", skill)
	install.Env = append(osEnv(), "HOME="+old, "USERPROFILE="+old, "XDG_STATE_HOME="+filepath.Join(old, "state"), "YTRACK_NO_UPDATE_NOTIFIER=1")
	if out, err := install.CombinedOutput(); err != nil {
		t.Fatalf("%v: %s", err, out)
	}
	version := regexp.MustCompile(`(?m)^  version:.*`)
	const stale = `  version: "0.1.0"`
	installed := filepath.Join(skill, "ytrack", "SKILL.md")
	text, err := os.ReadFile(installed)
	if err != nil || !version.Match(text) {
		t.Fatalf("no version in the installed skill: %v", err)
	}
	if err := os.WriteFile(installed, version.ReplaceAll(text, []byte(stale)), 0o600); err != nil {
		t.Fatal(err)
	}

	run := func(t *testing.T, bin string, args []string) hooks {
		// Not t.TempDir: a refresh left running may still write there when the test ends.
		home, err := os.MkdirTemp("", "ytrack-hooks-*")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			for range 50 {
				if os.RemoveAll(home) == nil {
					return
				}
				time.Sleep(20 * time.Millisecond)
			}
		})
		if err := os.CopyFS(filepath.Join(home, ".claude", "skills"), os.DirFS(skill)); err != nil {
			t.Fatal(err)
		}
		if err := os.Mkdir(filepath.Join(home, "empty"), 0o700); err != nil {
			t.Fatal(err)
		}
		id := strings.ReplaceAll(filepath.Base(home), "-", "")
		via := strings.Replace(proxy.URL, "http://", "http://"+id+":x@", 1)
		ctx, cancel := context.WithTimeout(t.Context(), time.Minute)
		defer cancel()
		cmd := exec.CommandContext(ctx, bin, args...)
		cmd.Dir = home
		cmd.Env = append(osEnv(),
			"HOME="+home, "USERPROFILE="+home, "PATH="+filepath.Join(home, "empty"), "XDG_STATE_HOME="+filepath.Join(home, "state"),
			"YTRACK_CONFIG_DIR="+filepath.Join(home, "config"), "YTRACK_CACHE_DIR="+filepath.Join(home, "cache"),
			"YTRACK_HOST="+yt.URL, "YTRACK_TOKEN="+fakeToken, "YTRACK_BROWSER=none", "YTRACK_NO_AUTO_UPGRADE=1",
			"HTTPS_PROXY="+via, "HTTP_PROXY="+via, "NO_PROXY=",
		)
		_ = cmd.Run()
		if ctx.Err() != nil {
			t.Fatalf("%s %q did not end", filepath.Base(bin), args)
		}
		_, err = os.Stat(filepath.Join(home, "state", "ytrack", "state.yml"))
		did := hooks{checked: err == nil}
		login := &http.Request{Header: http.Header{}}
		login.SetBasicAuth(id, "x")
		requested := func() bool {
			_, ok := asked.Load(login.Header.Get("Authorization"))
			return ok
		}
		for end := time.Now().Add(20 * time.Second); did.checked && !requested() && time.Now().Before(end); {
			time.Sleep(5 * time.Millisecond)
		}
		did.asked = requested()
		text, err := os.ReadFile(filepath.Join(home, ".claude", "skills", "ytrack", "SKILL.md"))
		did.refreshed = err == nil && string(version.Find(text)) != stale
		return did
	}

	cases := [][]string{
		{},
		{"--version"},
		{"nosuch"},
		{"--bogus"},
		{"version", "extra", "--help"},
		{"version", "--bogus"},
		{"auth", "nosuch"},
		{"completion", "nosuch"},
		{"help", "nosuch"},
		{"issue", "ls"},
		{"issue", "view", "APP-1", "--comments", "2"},
		{"issue", "view", "3", "--comments", "2"},
		{"issue", "view", "APP-1", "--comments=2", "2"},
		{"issue", "view", "APP-1", "2"},
		{"upgrade", "--auto", "--check"},
	}
	r := root.NewCmdRoot(cmdtest.New(t).Factory)
	r.InitDefaultHelpCmd()
	r.InitDefaultCompletionCmd()
	var walk func(c *cobra.Command)
	walk = func(c *cobra.Command) {
		path := strings.Fields(c.CommandPath())[1:]
		for n := range 5 {
			args := slices.Concat(path, slices.Repeat([]string{"x"}, n))
			cases = append(cases, args)
			if c.Flags().Lookup("json") != nil {
				field, _, _ := strings.Cut(c.Annotations["help:json-fields"], ",")
				with := append(slices.Clone(args), "--json")
				if field != "" {
					with = append(with, field)
				}
				cases = append(cases, with)
			}
		}
		for _, sub := range c.Commands() {
			walk(sub)
		}
	}
	for _, c := range r.Commands() {
		walk(c)
	}

	var mu sync.Mutex
	seen := map[hooks]int{}
	t.Run("all", func(t *testing.T) {
		for _, args := range cases {
			t.Run(strings.Join(args, " "), func(t *testing.T) {
				t.Parallel()
				want, got := run(t, b.golang, args), run(t, b.rust, args)
				if got != want {
					t.Errorf("got %+v, want %+v", got, want)
				}
				mu.Lock()
				defer mu.Unlock()
				seen[want]++
			})
		}
	})
	t.Logf("%d command lines: %+v", len(cases), seen)
	if seen[hooks{true, true, true}] == 0 || seen[hooks{}] == 0 {
		t.Errorf("the Go build's hooks always or never ran: %+v", seen)
	}
}
