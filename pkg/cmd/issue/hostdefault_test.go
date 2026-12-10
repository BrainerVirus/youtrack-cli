package issue_test

import (
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// sandboxAndWork is the setup behind the "issue not found on <sandbox>"
// sessions: sandbox (the default host) has only the OWN project, work has
// NSR and its issues, and when fenced is set work's auth paths tie it to
// /work/**. The working directory starts in /elsewhere, which no path maps.
func sandboxAndWork(t *testing.T, fenced bool) (env *cmdtest.Env, sandbox, work *cmdtest.FakeYouTrack) {
	t.Helper()
	env, sandbox, work = cmdtest.TwoHosts(t)
	sandbox.AddProject("OWN")
	work.SeedSampleIssues()
	work.SeedSampleProjects()
	if fenced {
		mustRun(t, env, "auth", "paths", "--host", work.URL(), "--add", "/work/**")
	}
	env.Factory.WorkDir = func() (string, error) { return "/elsewhere", nil }
	env.Reset()
	return env, sandbox, work
}

// keyCommands are a read and a write of an issue key that lives on work only.
var keyCommands = map[string][]string{
	"issue view":    {"issue", "view", "NSR-40", "--json", "idReadable"},
	"work-item add": {"work-item", "add", "NSR-40", "--duration", "1h"},
}

func TestDefaultHostForKeyOnOtherHost(t *testing.T) {
	for name, args := range keyCommands {
		t.Run("given no auth paths at all, "+name+" finds the key on work from an unmapped folder", func(t *testing.T) {
			env, sandbox, work := sandboxAndWork(t, false)
			mustRun(t, env, args...)
			if writes(sandbox) != 0 || issueGets(work)+writes(work) == 0 {
				t.Errorf("sandbox got %d writes, work %d issue reads and %d writes", writes(sandbox), issueGets(work), writes(work))
			}
			if want := "using " + work.Key() + " for NSR-* (the default host is " + sandbox.Key() + ")"; !strings.Contains(env.Stderr.String(), want) {
				t.Errorf("stderr = %q, want it to contain %q", env.Stderr, want)
			}
		})

		t.Run("given work is tied to other folders, "+name+" from an unmapped folder names the host it tried, why, and how to pick another", func(t *testing.T) {
			env, sandbox, work := sandboxAndWork(t, true)
			before := len(work.Requests())
			if code := env.Run(args...); code != 1 {
				t.Fatalf("exit %d: %s", code, env.Stderr)
			}
			got := env.Stderr.String()
			for _, want := range []string{
				"not found on " + sandbox.Key(),
				sandbox.Key() + " chosen as the default host",
				"--host",
				"ytrack auth paths add",
			} {
				if !strings.Contains(got, want) {
					t.Errorf("stderr = %q, want it to contain %q", got, want)
				}
			}
			if strings.Contains(got, work.Key()) || len(work.Requests()) != before {
				t.Errorf("work was named or reached (%d requests): %q", len(work.Requests())-before, got)
			}
		})

		t.Run("given work is tied to other folders, "+name+" from a folder mapped to work goes to work only", func(t *testing.T) {
			env, sandbox, _ := sandboxAndWork(t, true)
			before := len(sandbox.Requests())
			env.Factory.WorkDir = func() (string, error) { return "/work/repo", nil }
			mustRun(t, env, args...)
			if n := len(sandbox.Requests()) - before; n != 0 || strings.Contains(env.Stderr.String(), "using ") {
				t.Errorf("sandbox got %d requests; stderr = %q", n, env.Stderr)
			}
		})

		t.Run("given work is tied to other folders, "+name+" with --host work from an unmapped folder goes to work only", func(t *testing.T) {
			env, sandbox, work := sandboxAndWork(t, true)
			before := len(sandbox.Requests())
			mustRun(t, env, append(args, "--host", work.URL())...)
			if n := len(sandbox.Requests()) - before; n != 0 {
				t.Errorf("sandbox got %d requests; stderr = %q", n, env.Stderr)
			}
		})
	}

	t.Run("given work is tied to other folders and the default host has the key's project, a missing issue gets no host hint", func(t *testing.T) {
		env, sandbox, _ := sandboxAndWork(t, true)
		sandbox.AddProject("NSR")
		if code := env.Run("issue", "view", "NSR-40"); code != 1 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		if got := env.Stderr.String(); strings.Contains(got, "--host") || strings.Contains(got, "auth paths") {
			t.Errorf("stderr = %q, want no host hint", got)
		}
	})

	t.Run("given work is tied to other folders, the hint is the whole tail of the not-found", func(t *testing.T) {
		env, sandbox, _ := sandboxAndWork(t, true)
		if code := env.Run("issue", "view", "NSR-40"); code != 1 {
			t.Fatalf("exit %d: %s", code, env.Stderr)
		}
		want := "ytrack: issue NSR-40 not found on " + sandbox.Key() + " (or you cannot see it); " + sandbox.Key() +
			" chosen as the default host; to use another logged-in host, pass --host <host>, or tie this folder to it" +
			" with `ytrack auth paths add '<dir>/**' --host <host>`\n"
		if env.Stderr.String() != want {
			t.Errorf("stderr = %q, want %q", env.Stderr, want)
		}
	})
}
