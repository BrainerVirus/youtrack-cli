package main

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// fakeGH is an in-memory gh and git: issues, comments, open PRs by branch
// and the remote tree of each branch. It records every write.
type fakeGH struct {
	issues   []map[string]any
	comments map[int][]string
	prs      map[string]int // head branch -> open PR number
	trees    map[string]string
	writes   []string
	failCmd  string
}

func newFakeGH() *fakeGH {
	return &fakeGH{comments: map[int][]string{}, prs: map[string]int{}, trees: map[string]string{}}
}

func (f *fakeGH) addIssue(state string, k key) int {
	n := len(f.issues) + 1
	f.issues = append(f.issues, map[string]any{"number": n, "state": state, "body": "text\n\n" + k.marker() + "\n"})
	return n
}

func (f *fakeGH) state(n int) any { return f.issues[n-1]["state"] }

func (f *fakeGH) run(stdin, name string, args ...string) (string, error) {
	line := name + " " + strings.Join(args, " ")
	if f.failCmd != "" && strings.HasPrefix(line, f.failCmd) {
		return "", fmt.Errorf("%s failed", f.failCmd)
	}
	num := func(s string) int {
		var n int
		_, _ = fmt.Sscan(s, &n)
		return n
	}
	switch {
	case name == "gh" && args[0] == "api":
		var b strings.Builder
		for _, is := range f.issues {
			j, _ := json.Marshal(is)
			b.Write(j)
			b.WriteString("\n")
		}
		// A pull request carrying a marker: the list must skip it.
		b.WriteString(`{"number":99,"state":"open","body":"<!-- upstream:kind=review;item=youtrack;version=2026.3 -->","pull_request":{}}` + "\n")
		return b.String(), nil
	case name == "gh" && args[0] == "issue" && args[1] == "view":
		cs := []map[string]string{}
		for _, c := range f.comments[num(args[2])] {
			cs = append(cs, map[string]string{"body": c})
		}
		j, _ := json.Marshal(map[string]any{"body": f.issues[num(args[2])-1]["body"], "comments": cs})
		return string(j), nil
	case name == "gh" && args[0] == "pr" && args[1] == "list":
		if n, ok := f.prs[args[3]]; ok {
			return fmt.Sprintf(`[{"number":%d}]`, n), nil
		}
		return "[]", nil
	case name == "git" && args[0] == "rev-parse" && args[1] == "HEAD":
		return "basesha\n", nil
	case name == "git" && args[0] == "rev-parse" && args[1] == "HEAD^{tree}":
		return "newtree\n", nil
	case name == "git" && args[0] == "fetch":
		if f.trees[args[3]] == "" {
			return "", fmt.Errorf("couldn't find remote ref %s", args[3])
		}
		f.trees["FETCH_HEAD"] = f.trees[args[3]]
		return "", nil
	case name == "git" && args[0] == "rev-parse":
		return f.trees["FETCH_HEAD"] + "\n", nil
	case name == "git":
		if args[0] == "push" || args[0] == "commit" {
			f.writes = append(f.writes, line)
		}
		return "", nil
	}
	f.writes = append(f.writes, line)
	switch {
	case args[0] == "issue" && args[1] == "create":
		f.issues = append(f.issues, map[string]any{"number": len(f.issues) + 1, "state": "open", "body": stdin})
	case args[0] == "issue" && args[1] == "comment":
		f.comments[num(args[2])] = append(f.comments[num(args[2])], stdin)
	case args[0] == "issue" && args[1] == "close":
		f.issues[num(args[2])-1]["state"] = "closed"
	case args[0] == "issue" && args[1] == "reopen":
		f.issues[num(args[2])-1]["state"] = "open"
	case args[0] == "pr" && args[1] == "create":
		f.prs[args[5]] = 7
	case args[0] == "pr" && args[1] == "close":
		for b, n := range f.prs {
			if fmt.Sprint(n) == args[2] {
				delete(f.prs, b)
			}
		}
	}
	return "", nil
}

func (f *fakeGH) count(prefix string) int {
	n := 0
	for _, w := range f.writes {
		if strings.HasPrefix(w, prefix) {
			n++
		}
	}
	return n
}

func testGitHub(t *testing.T, f *fakeGH) (*github, gitOps) {
	t.Helper()
	logf := func(string, ...any) {}
	root := t.TempDir()
	if err := os.MkdirAll(filepath.Join(root, "api", "contract"), 0o750); err != nil {
		t.Fatal(err)
	}
	return &github{issues: f, prs: f, repo: "o/r", log: logf}, gitOps{r: f, root: root, log: logf}
}

var testPlan = Plan{
	Reviews:  []Review{{Item: itemYouTrack, Version: "2026.3", Title: "YouTrack 2026.3 released", Body: "notes"}},
	PRs:      []PR{{Branch: branchSnapshot, Title: "chore(contract): refresh", Body: "body", Files: map[string]string{fileSnapshot: "{}\n"}}},
	ClosePRs: []string{branchGo},
}

func TestPublishOpensEachSignalOnce(t *testing.T) {
	f := newFakeGH()
	f.prs[branchGo] = 5 // a stale toolchain PR
	g, git := testGitHub(t, f)
	if err := publish(g, git, testPlan, "https://run/1"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create") != 1 || f.count("gh pr create --base main --head "+branchSnapshot) != 1 ||
		f.count("gh pr merge "+branchSnapshot+" --auto --squash") != 1 || f.count("git push --quiet --force origin HEAD:refs/heads/"+branchSnapshot) != 1 {
		t.Errorf("writes: %q", f.writes)
	}
	if f.count("gh pr close 5") != 1 {
		t.Errorf("the stale toolchain PR stayed open: %q", f.writes)
	}
	b, err := os.ReadFile(filepath.Join(git.root, "api", "contract", "openapi-snapshot.json"))
	if err != nil || string(b) != "{}\n" {
		t.Errorf("snapshot written as %q, %v", b, err)
	}
	marker := key{"review", itemYouTrack, "2026.3"}.marker()
	if body, _ := f.issues[0]["body"].(string); !strings.Contains(body, marker) {
		t.Errorf("issue body lacks its marker: %q", body)
	}

	// A rerun: the issue exists, the remote branch holds the same tree, the
	// PR is open. Nothing is created or pushed again.
	f.trees[branchSnapshot] = "newtree"
	f.writes = nil
	if err := publish(g, git, testPlan, "https://run/2"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create") != 0 || f.count("gh pr create") != 0 || f.count("git push") != 0 {
		t.Errorf("rerun duplicated: %q", f.writes)
	}
	if f.count("gh pr edit 7") != 1 {
		t.Errorf("rerun did not update the open PR: %q", f.writes)
	}
}

func TestPublishNeverReopensASeenReview(t *testing.T) {
	f := newFakeGH()
	f.addIssue("closed", key{"review", itemYouTrack, "2026.3"})
	g, git := testGitHub(t, f)
	if err := publish(g, git, Plan{Reviews: testPlan.Reviews}, "u"); err != nil {
		t.Fatal(err)
	}
	if len(f.writes) != 0 {
		t.Errorf("a closed review was acted on: %q", f.writes)
	}
}

func TestPublishFailsOnUncheckedSourcesAfterTheRest(t *testing.T) {
	f := newFakeGH()
	g, git := testGitHub(t, f)
	err := publish(g, git, Plan{Reviews: testPlan.Reviews, Errors: []string{"go: down"}}, "u")
	if err == nil || !strings.Contains(err.Error(), "go: down") {
		t.Errorf("publish = %v, want the source error", err)
	}
	if f.count("gh issue create") != 1 {
		t.Errorf("the other signals were not published: %q", f.writes)
	}
}

func TestDryRunWritesNothing(t *testing.T) {
	f := newFakeGH()
	g, git := testGitHub(t, f)
	g.dryRun, git.dryRun = true, true
	if err := publish(g, git, testPlan, "u"); err != nil {
		t.Fatal(err)
	}
	if err := dependabot(g, "https://pr/1", "version-update:semver-patch", "x", "1.0.0", "1.0.1"); err != nil {
		t.Fatal(err)
	}
	if len(f.writes) != 0 {
		t.Errorf("dry run wrote: %q", f.writes)
	}
	if _, err := os.Stat(filepath.Join(git.root, filepath.FromSlash(fileSnapshot))); err == nil {
		t.Error("dry run wrote the snapshot")
	}
}

func TestCIResultTracksOneIssuePerWorkflowAndBranch(t *testing.T) {
	f := newFakeGH()
	g, _ := testGitHub(t, f)
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	must(ciResult(g, "CI", "main", "failure", "https://run/1"))
	must(ciResult(g, "CI", "main", "failure", "https://run/1")) // the same run, delivered twice
	must(ciResult(g, "CI", "main", "failure", "https://run/2"))
	if f.count("gh issue create") != 1 || f.count("gh issue comment 1") != 1 {
		t.Fatalf("writes: %q", f.writes)
	}
	must(ciResult(g, "Vulnerabilities", "main", "failure", "https://run/3"))
	if f.count("gh issue create") != 2 {
		t.Errorf("another workflow shares the CI issue: %q", f.writes)
	}
	must(ciResult(g, "CI", "main", "success", "https://run/4"))
	if f.state(1) != "closed" || f.state(2) != "open" {
		t.Errorf("states: %v, %v", f.state(1), f.state(2))
	}
	must(ciResult(g, "CI", "main", "failure", "https://run/5"))
	if f.state(1) != "open" || f.count("gh issue reopen 1") != 1 {
		t.Errorf("a regression did not reopen #1: %q", f.writes)
	}
	f.writes = nil
	must(ciResult(g, "CI", "feat/x", "failure", "u"))
	must(ciResult(g, "CI", "main", "cancelled", "u"))
	if len(f.writes) != 0 {
		t.Errorf("an unwatched branch or conclusion wrote: %q", f.writes)
	}
	if body, _ := f.issues[0]["body"].(string); !strings.Contains(body, "main is red") {
		t.Errorf("main's issue body: %q", body)
	}
}

func TestDependabotMergesCompatibleAndFlagsMajors(t *testing.T) {
	f := newFakeGH()
	g, _ := testGitHub(t, f)
	if err := dependabot(g, "https://pr/1", "version-update:semver-minor", "golang.org/x/net", "0.64.0", "0.65.0"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh pr review https://pr/1 --approve") != 1 || f.count("gh pr merge https://pr/1 --auto --squash") != 1 {
		t.Errorf("writes: %q", f.writes)
	}

	f.writes = nil
	for range 2 { // a re-run opens no second issue
		if err := dependabot(g, "https://pr/2", "version-update:semver-major", "actions/checkout", "7.0.1", "8.0.0"); err != nil {
			t.Fatal(err)
		}
	}
	if f.count("gh pr merge") != 0 || f.count("gh pr edit https://pr/2 --add-label needs-review") != 2 || f.count("gh issue create") != 1 {
		t.Errorf("writes: %q", f.writes)
	}
	if body, _ := f.issues[0]["body"].(string); !strings.Contains(body, "`7.0.1` -> `8.0.0`") || !strings.Contains(body, "https://pr/2") {
		t.Errorf("issue body: %q", body)
	}

	f.writes = nil
	if err := dependabot(g, "https://pr/3", "version-update:semver-patch", "sigstore/cosign-installer", "4.1.4", "4.1.5"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh pr merge") != 0 || f.count("gh pr edit https://pr/3 --add-label") != 1 || f.count("gh issue create") != 0 {
		t.Errorf("a signing action: %q", f.writes)
	}
}

func TestMarkerRoundTrips(t *testing.T) {
	k := key{"review", "dependabot:a/b, c/d", "v2"}
	got, ok := parseMarker("x " + k.marker() + " y")
	if !ok || got != k.normalized() || findIssue([]issue{{Number: 1, key: got}}, k, "") == nil {
		t.Errorf("parseMarker(%q) = %+v, %v", k.marker(), got, ok)
	}
}
