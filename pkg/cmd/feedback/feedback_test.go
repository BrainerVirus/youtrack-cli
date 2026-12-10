package feedback_test

import (
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/feedback"
)

// feedbackEnv is an isolated ytrack whose config, cache, state and data
// live under a temp home, with the machine and user names fixed, zsh as
// the shell and only bin (where tests put a fake gh) on PATH.
func feedbackEnv(t *testing.T) (env *cmdtest.Env, home, bin string) {
	t.Helper()
	env = cmdtest.New(t)
	// Resolved, so paths match what the OS reports (macOS: /var is /private/var).
	home, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	bin = filepath.Join(home, "bin")
	if err := os.MkdirAll(bin, 0o755); err != nil {
		t.Fatal(err)
	}
	for k, v := range map[string]string{
		"HOME": home, "USERPROFILE": home, "PATH": bin, "SHELL": "/bin/zsh", "FPATH": "",
		"YTRACK_CONFIG_DIR": filepath.Join(home, ".config", "ytrack"),
		"YTRACK_CACHE_DIR":  filepath.Join(home, ".cache", "ytrack"),
		"XDG_STATE_HOME":    filepath.Join(home, ".local", "state"),
		"XDG_DATA_HOME":     filepath.Join(home, ".local", "share"),
		"LocalAppData":      filepath.Join(home, "AppData", "Local"),
		"CI":                "", "YTRACK_TIMEOUT": "",
	} {
		t.Setenv(k, v)
	}
	env.ConfigDir = filepath.Join(home, ".config", "ytrack")
	t.Cleanup(feedback.SetMachine("jp-laptop", "jperez"))
	project := filepath.Join(home, "src", "acme-portal")
	if err := os.MkdirAll(project, 0o755); err != nil {
		t.Fatal(err)
	}
	env.Factory.WorkDir = func() (string, error) { return project, nil }
	return env, home, bin
}

// fakeGH writes a gh that is logged in (or not) and records its arguments
// and standard input in dir/gh.args and dir/gh.stdin, with shell builtins
// only (PATH holds nothing else).
func fakeGH(t *testing.T, bin string, loggedIn bool) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the fake gh is a shell script")
	}
	status := "0"
	if !loggedIn {
		status = "1"
	}
	script := `#!/bin/sh
if [ "$1" = auth ]; then exit ` + status + `; fi
printf '%s\n' "$@" > "` + bin + `/gh.args"
while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done > "` + bin + `/gh.stdin"
echo https://github.com/BrainerVirus/youtrack-cli/issues/999
`
	if err := os.WriteFile(filepath.Join(bin, "gh"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
}

func read(t *testing.T, p string) string {
	t.Helper()
	b, err := os.ReadFile(p)
	if err != nil {
		return ""
	}
	return string(b)
}

var report = []string{
	"feedback", "--title", "issue view fails on KRN-42 at acme.youtrack.cloud",
	"--actual", "JPerez on JP-LAPTOP got: issue KRN-42 not found on acme.youtrack.cloud; token perm:abc.def.ghi1234567890; in D:\\src\\acme-portal\\app",
	"--expected", "the issue, as in https://acme.youtrack.cloud/issue/KRN-42?tab=1",
	"--command", "ytrack issue view KRN-42 --comments --host acme.youtrack.cloud",
}

func TestFeedbackDryRun(t *testing.T) {
	env, _, bin := feedbackEnv(t)
	fakeGH(t, bin, true)
	code := env.Run(append(report, "--dry-run")...)
	if code != 0 {
		t.Fatalf("exit %d: %s", code, env.Stderr)
	}
	t.Run("given --dry-run, it prints the exact scrubbed issue", func(t *testing.T) {
		exe, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		out := strings.NewReplacer(runtime.GOOS+"/"+runtime.GOARCH, "{{OS/ARCH}}", exe, "{{EXE}}", filepath.Dir(exe), "{{EXEDIR}}").Replace(env.Stdout.String())
		cmdtest.Golden(t, "dry-run", out)
	})
	t.Run("given --dry-run, it says on stderr what scrubbing cannot catch", func(t *testing.T) {
		if !strings.Contains(env.Stderr.String(), "cannot recognize people or saved searches it does not know") {
			t.Errorf("stderr %q", env.Stderr)
		}
	})
	t.Run("given --dry-run, it sends nothing", func(t *testing.T) {
		if read(t, filepath.Join(bin, "gh.args")) != "" || len(env.Browser.URLs) != 0 {
			t.Error("a dry run sent the issue")
		}
	})
	t.Run("given private data in every field, none of it is printed", func(t *testing.T) {
		for _, secret := range []string{"krn", "acme", "jperez", "jp-laptop", "perm:", "ghi1234567890", "tab=1", "portal"} {
			if strings.Contains(strings.ToLower(env.Stdout.String()), secret) {
				t.Errorf("the payload contains %q", secret)
			}
		}
	})
}

func TestFeedbackScrubsLoggedInHosts(t *testing.T) {
	env, _, bin := feedbackEnv(t)
	fakeGH(t, bin, true)
	yt := cmdtest.NewFakeYouTrack(t, "")
	env.Login(yt)
	code := env.Run("feedback", "--title", "slow on "+yt.Key(), "--actual", "as jdoe (John Doe)", "--dry-run")
	if code != 0 {
		t.Fatalf("exit %d: %s", code, env.Stderr)
	}
	out := env.Stdout.String()
	t.Run("given a logged-in host, its address, login and name never appear", func(t *testing.T) {
		for _, secret := range []string{yt.Key(), yt.URL(), "jdoe", "John Doe", yt.Token} {
			if strings.Contains(out, secret) {
				t.Errorf("the payload contains %q:\n%s", secret, out)
			}
		}
	})
	t.Run("given a logged-in host, the doctor report names it by placeholder", func(t *testing.T) {
		if !strings.Contains(out, `"id": "auth@<host-1>"`) || !strings.Contains(out, "Title: bug: slow on <host-1>") {
			t.Errorf("payload:\n%s", out)
		}
	})
}

func TestFeedbackSend(t *testing.T) {
	t.Run("given no terminal and no --yes, it refuses and sends nothing", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, true)
		code := env.Run(report...)
		if !env.IsUsageError(code) || !strings.Contains(env.Stderr.String(), "pass --yes") {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
		if read(t, filepath.Join(bin, "gh.args")) != "" {
			t.Error("it ran gh issue create")
		}
	})
	t.Run("given --yes and a logged-in gh, it creates the issue with gh", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, true)
		if code := env.Run(append(report, "--yes")...); code != 0 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		args := read(t, filepath.Join(bin, "gh.args"))
		for _, want := range []string{"issue\ncreate\n-R\nBrainerVirus/youtrack-cli\n", "--title\nbug: issue view fails on <PROJ-N> at <host>\n", "--body-file\n-\n", "--label\nbug\n"} {
			if !strings.Contains(args, want) {
				t.Errorf("gh args lack %q:\n%s", want, args)
			}
		}
		body := read(t, filepath.Join(bin, "gh.stdin"))
		if !strings.Contains(body, "### Command\n\n```sh\nytrack issue view <PROJ-N> --comments --host <value>\n```") || strings.Contains(body, "acme") {
			t.Errorf("body:\n%s", body)
		}
		if !strings.Contains(env.Stderr.String(), "Created https://github.com/BrainerVirus/youtrack-cli/issues/999") {
			t.Errorf("stderr %s", env.Stderr)
		}
	})
	t.Run("given a terminal answered no, it sends nothing and exits 2", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, true)
		env.Interactive()
		env.Stdin.WriteString("n\n")
		if code := env.Run(report...); code != 2 {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
		if read(t, filepath.Join(bin, "gh.args")) != "" {
			t.Error("it ran gh issue create")
		}
	})
	t.Run("given a terminal answered yes, it sends", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, true)
		env.Interactive()
		env.Stdin.WriteString("y\n")
		if code := env.Run(report...); code != 0 || read(t, filepath.Join(bin, "gh.args")) == "" {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
	})
	t.Run("given gh not logged in, it opens a prefilled new-issue page", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, false)
		if code := env.Run(append(report, "--yes")...); code != 0 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		if len(env.Browser.URLs) != 1 {
			t.Fatalf("opened %v", env.Browser.URLs)
		}
		u, err := url.Parse(env.Browser.URLs[0])
		if err != nil {
			t.Fatal(err)
		}
		q := u.Query()
		if u.Host != "github.com" || u.Path != "/BrainerVirus/youtrack-cli/issues/new" || q.Get("labels") != "bug" ||
			!strings.HasPrefix(q.Get("title"), "bug: ") || !strings.Contains(q.Get("body"), "### What happened") {
			t.Errorf("opened %s", u)
		}
		if strings.Contains(env.Browser.URLs[0], "acme") {
			t.Error("the URL carries a host")
		}
	})
	t.Run("given a body too long for a link, it saves it to a file and prints the path", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, false)
		long := strings.Repeat("the list hangs while paging. ", 400)
		if code := env.Run("feedback", "--title", "hang", "--actual", long, "--yes"); code != 0 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		_, after, ok := strings.Cut(env.Stderr.String(), "paste the body from ")
		path, _, _ := strings.Cut(after, "\n")
		if !ok || !strings.Contains(read(t, path), "the list hangs") {
			t.Fatalf("stderr %s", env.Stderr)
		}
		t.Cleanup(func() { _ = os.Remove(path) })
		if len(env.Browser.URLs) != 1 || strings.Contains(env.Browser.URLs[0], "body=") {
			t.Errorf("opened %v", env.Browser.URLs)
		}
	})
	t.Run("given --kind security, it prints the private advisory link and sends nothing", func(t *testing.T) {
		env, _, bin := feedbackEnv(t)
		fakeGH(t, bin, true)
		code := env.Run("feedback", "--kind", "security", "--title", "x", "--yes")
		if code != 1 || !strings.Contains(env.Stderr.String(), feedback.AdvisoryURL) {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
		if read(t, filepath.Join(bin, "gh.args")) != "" || len(env.Browser.URLs) != 0 || env.Stdout.Len() != 0 {
			t.Error("a security report went out")
		}
	})
	t.Run("given no terminal and no --title, it is a usage error", func(t *testing.T) {
		env, _, _ := feedbackEnv(t)
		if code := env.Run("feedback", "--dry-run"); !env.IsUsageError(code) {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
	})
	t.Run("given an unknown --kind, it is a usage error", func(t *testing.T) {
		env, _, _ := feedbackEnv(t)
		if code := env.Run("feedback", "--kind", "rant", "--title", "x", "--dry-run"); !env.IsUsageError(code) {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
	})
}
