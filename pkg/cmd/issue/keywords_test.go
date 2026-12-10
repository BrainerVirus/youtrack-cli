package issue_test

import (
	"strings"
	"testing"
)

func TestIssueCommandKeywords(t *testing.T) {
	t.Run("on an English instance, a command with for is sent once, as written, without a note", func(t *testing.T) {
		env, yt := writable(t)
		mustRun(t, env, "issue", "command", "NSR-40", "State Fixed for me")
		if reqs := requests(yt, "POST", "/api/commands"); len(reqs) != 1 || bodyOf(t, reqs[0])["query"] != "State Fixed for me" {
			t.Fatalf("requests = %+v", reqs)
		}
		if strings.Contains(env.Stderr.String(), "note:") {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})

	t.Run("on a non-English instance, a rejected for is applied as Assignee, with a note", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "State Fixed for jroe")
		if got := lastPost(t, yt, "/api/commands")["query"]; got != "State Fixed Assignee jroe" {
			t.Errorf("applied %q", got)
		}
		if got := storedField(t, yt, "NSR-40", "Assignee"); got.(map[string]any)["login"] != "jroe" {
			t.Errorf("Assignee = %v", got)
		}
		if got := storedField(t, yt, "NSR-40", "State"); got.(map[string]any)["name"] != "Fixed" {
			t.Errorf("State = %v", got)
		}
		if want := `note: applying "State Fixed Assignee jroe" for "State Fixed for jroe"`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr lacks %q: %q", want, env.Stderr)
		}
	})

	t.Run("on a non-English instance, in <project> is applied as Project <project>", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "in OPS")
		if got := lastPost(t, yt, "/api/commands")["query"]; got != "Project OPS" {
			t.Errorf("applied %q", got)
		}
	})

	t.Run("given --dry-run on a non-English instance, it previews the rewritten command", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "for me", "--dry-run", "--json", "command,commands")
		if n := len(requests(yt, "POST", "/api/commands")); n != 0 {
			t.Errorf("it applied %d commands", n)
		}
		got := decodeJSON[map[string]any](t, env.Stdout.Bytes())
		if got["command"] != "Assignee me" || strings.Contains(env.Stdout.String(), `"error":true`) {
			t.Errorf("got %v", got)
		}
	})

	t.Run("when the rewrite does not help either, it reports YouTrack's answer to the command as written", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		if code := env.Run("issue", "command", "NSR-40", "State Bogus for me"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		reqs := requests(yt, "POST", "/api/commands")
		if len(reqs) != 1 || bodyOf(t, reqs[0])["query"] != "State Bogus for me" {
			t.Errorf("applied %+v", reqs)
		}
		if strings.Contains(env.Stderr.String(), "note:") || !strings.Contains(env.Stderr.String(), "nothing was changed") {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})
}
