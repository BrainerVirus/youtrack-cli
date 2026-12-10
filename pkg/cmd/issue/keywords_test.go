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

	t.Run("given a value that starts with In, it rewrites only for, once, and applies it", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "State In Progress for me")
		applied := requests(yt, "POST", "/api/commands")
		if len(applied) != 2 || bodyOf(t, applied[1])["query"] != "State In Progress Assignee me" {
			t.Fatalf("applied %+v; want the command as written, then State In Progress Assignee me once", applied)
		}
		if got := storedField(t, yt, "NSR-40", "State"); got.(map[string]any)["name"] != "In Progress" {
			t.Errorf("State = %v", got)
		}
		if want := `note: applying "State In Progress Assignee me" for "State In Progress for me"`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr lacks %q: %q", want, env.Stderr)
		}
	})

	t.Run("given a value in the instance's language, for is still rewritten", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "State En curso for me")
		if got := lastPost(t, yt, "/api/commands")["query"]; got != "State En curso Assignee me" {
			t.Errorf("applied %q", got)
		}
	})

	t.Run("given in <project> after a value that starts with In, only the keyword in is rewritten", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "State In Progress in OPS", "--dry-run", "--json", "command")
		if got := decodeJSON[map[string]any](t, env.Stdout.Bytes())["command"]; got != "State In Progress Project OPS" {
			t.Errorf("previewed %q", got)
		}
	})

	t.Run("given --dry-run, it previews candidates and never applies one", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "State In Progress for me", "--dry-run")
		if n := len(requests(yt, "POST", "/api/commands")); n != 0 {
			t.Errorf("it applied %d commands", n)
		}
	})

	t.Run("given the command comment for me, the keyword is rewritten and the --comment text is sent as typed", func(t *testing.T) {
		// Documents current behaviour: YouTrack reads "comment" as a command
		// and rejects "for", so the rewrite applies; the comment text is not
		// a command and never changes.
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "command", "NSR-40", "comment for me", "--comment", "for me in OPS")
		body := lastPost(t, yt, "/api/commands")
		if body["query"] != "comment Assignee me" || body["comment"] != "for me in OPS" {
			t.Errorf("applied %v", body)
		}
	})
}

func TestIssueSearchNegatedFor(t *testing.T) {
	t.Run("given for: -me on a non-English instance, it counts Assignee: -me", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "count", "for: -me", "--json", "query")
		if got := decodeJSON[map[string]any](t, env.Stdout.Bytes())["query"]; got != "Assignee: -me" {
			t.Errorf("query = %v", got)
		}
		if !strings.Contains(env.Stderr.String(), `note: searching "Assignee:" for "for:"`) {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})

	t.Run("given -for:, which YouTrack does not parse in any language, it is sent as typed without a note", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "count", "--json", "query", "--", "-for: me")
		if got := decodeJSON[map[string]any](t, env.Stdout.Bytes())["query"]; got != "-for: me" {
			t.Errorf("query = %v", got)
		}
		if strings.Contains(env.Stderr.String(), "note:") {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})
}
