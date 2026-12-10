package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"regexp"
	"strings"
)

// Labels and the assignee of every issue the pipeline opens.
const (
	labelUpstream = "upstream"
	labelBreak    = "upstream-break"
	labelReview   = "upstream-review"
	labelNeeds    = "needs-review"
	assignee      = "BrainerVirus"
	baseBranch    = "main"
)

// runner runs a command (gh or git) and returns its stdout. Tests fake it.
type runner interface {
	run(stdin, name string, args ...string) (string, error)
}

// execRunner runs real commands in dir; env entries are added to os.Environ.
type execRunner struct {
	dir string
	env []string
}

func (r execRunner) run(stdin, name string, args ...string) (string, error) {
	cmd := exec.Command(name, args...) //nolint:gosec // G204: only gh and git, with arguments this tool builds
	cmd.Dir = r.dir
	cmd.Env = append(os.Environ(), r.env...)
	if stdin != "" {
		cmd.Stdin = strings.NewReader(stdin)
	}
	var out, errb bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, &errb
	if err := cmd.Run(); err != nil {
		return out.String(), fmt.Errorf("%s %s: %w: %s", name, strings.Join(args, " "), err, strings.TrimSpace(errb.String()))
	}
	return out.String(), nil
}

// key identifies an issue; its hidden marker carries it.
type key struct {
	Kind    string // review or break
	Item    string
	Version string
}

var markerValue = strings.NewReplacer(";", ",", "=", ":", "--", "-", ">", "", " ", "_")

func (k key) marker() string {
	return fmt.Sprintf("<!-- upstream:kind=%s;item=%s;version=%s -->",
		markerValue.Replace(k.Kind), markerValue.Replace(k.Item), markerValue.Replace(k.Version))
}

var reMarker = regexp.MustCompile(`<!-- upstream:kind=([^;]*);item=([^;]*);version=(\S*) -->`)

func parseMarker(body string) (key, bool) {
	m := reMarker.FindStringSubmatch(body)
	if m == nil {
		return key{}, false
	}
	return key{Kind: m[1], Item: m[2], Version: m[3]}, true
}

// normalized is k as its marker reads back, so a key built from raw values
// matches one parsed from an issue.
func (k key) normalized() key {
	n, _ := parseMarker(k.marker())
	return n
}

type issue struct {
	Number      int       `json:"number"`
	State       string    `json:"state"`
	Body        string    `json:"body"`
	PullRequest *struct{} `json:"pull_request"`
	key         key
}

// github is the gh CLI on this repository. Issue writes may use another
// token than PR writes (the workflow's GITHUB_TOKEN versus the
// AUTOMATION_TOKEN PAT whose pushes and merges start workflows).
type github struct {
	issues runner
	prs    runner
	repo   string // owner/name; empty lets gh resolve {owner}/{repo}
	dryRun bool
	log    func(format string, a ...any)
}

func (g *github) repoPath() string {
	if g.repo != "" {
		return g.repo
	}
	return "{owner}/{repo}"
}

// listIssues lists open and closed issues with the upstream label through
// the REST API (not the search index, which lags), every page.
func (g *github) listIssues() ([]issue, error) {
	out, err := g.issues.run("", "gh", "api",
		"repos/"+g.repoPath()+"/issues?state=all&labels="+labelUpstream+"&per_page=100",
		"--paginate", "--jq", ".[]")
	if err != nil {
		return nil, err
	}
	dec := json.NewDecoder(strings.NewReader(out))
	var all []issue
	for {
		var is issue
		if err := dec.Decode(&is); errors.Is(err, io.EOF) {
			return all, nil
		} else if err != nil {
			return nil, fmt.Errorf("parse the issue list: %w", err)
		}
		if is.PullRequest != nil {
			continue
		}
		if k, ok := parseMarker(is.Body); ok {
			is.key = k
			all = append(all, is)
		}
	}
}

func findIssue(all []issue, k key, state string) *issue {
	k = k.normalized()
	for i := range all {
		if all[i].key == k && (state == "" || all[i].State == state) {
			return &all[i]
		}
	}
	return nil
}

func (g *github) write(r runner, what, stdin string, args ...string) (string, error) {
	if g.dryRun {
		g.log("would %s", what)
		return "", nil
	}
	g.log("%s", what)
	return r.run(stdin, "gh", args...)
}

func (g *github) createIssue(k key, title, body string) error {
	label := labelReview
	if k.Kind == "break" {
		label = labelBreak
	}
	_, err := g.write(g.issues, "create issue: "+title, body+"\n\n"+k.marker()+"\n",
		"issue", "create", "--title", title, "--body-file", "-",
		"--label", labelUpstream, "--label", label, "--assignee", assignee)
	return err
}

// commentOnce comments on issue n unless its body or a comment already
// holds marker.
func (g *github) commentOnce(n int, body, marker string) error {
	num := fmt.Sprint(n)
	if !g.dryRun {
		out, err := g.issues.run("", "gh", "issue", "view", num, "--json", "body,comments")
		if err != nil {
			return err
		}
		var v struct {
			Body     string `json:"body"`
			Comments []struct {
				Body string `json:"body"`
			} `json:"comments"`
		}
		if err := json.Unmarshal([]byte(out), &v); err != nil {
			return err
		}
		if strings.Contains(v.Body, marker) {
			return nil
		}
		for _, c := range v.Comments {
			if strings.Contains(c.Body, marker) {
				return nil
			}
		}
	}
	_, err := g.write(g.issues, "comment on #"+num, body+"\n\n"+marker+"\n",
		"issue", "comment", num, "--body-file", "-")
	return err
}

// noticeReview opens a review issue unless one with its key exists in any
// state: a closed one means a human has seen it.
func (g *github) noticeReview(all []issue, r Review) error {
	k := key{"review", r.Item, r.Version}
	if is := findIssue(all, k, ""); is != nil {
		g.log("%s %s already noticed in #%d (%s)", r.Item, r.Version, is.Number, is.State)
		return nil
	}
	return g.createIssue(k, r.Title, r.Body)
}

// reportBreak upserts the one break issue for k: create it, comment on the
// open one once per run, or reopen a closed one.
func (g *github) reportBreak(all []issue, k key, title, body, runURL string) error {
	runMarker := "<!-- upstream:run=" + markerValue.Replace(runURL) + " -->"
	is := findIssue(all, k, "open")
	if is == nil {
		is = findIssue(all, k, "closed")
		if is == nil {
			return g.createIssue(k, title, body+"\n"+runMarker)
		}
		if _, err := g.write(g.issues, fmt.Sprintf("reopen #%d", is.Number), "",
			"issue", "reopen", fmt.Sprint(is.Number)); err != nil {
			return err
		}
	}
	return g.commentOnce(is.Number, "Failed again: "+runURL+"\n\n"+body, runMarker)
}

// resolveBreak closes the open break issue for k, if any, commenting once.
func (g *github) resolveBreak(all []issue, k key, comment, runURL string) error {
	is := findIssue(all, k, "open")
	if is == nil {
		return nil
	}
	if err := g.commentOnce(is.Number, comment, "<!-- upstream:resolved run="+markerValue.Replace(runURL)+" -->"); err != nil {
		return err
	}
	_, err := g.write(g.issues, fmt.Sprintf("close #%d", is.Number), "",
		"issue", "close", fmt.Sprint(is.Number), "--reason", "completed")
	return err
}

// openPR returns the number of the open PR from branch into main, or 0.
func (g *github) openPR(branch string) (int, error) {
	out, err := g.prs.run("", "gh", "pr", "list", "--head", branch, "--base", baseBranch,
		"--state", "open", "--json", "number")
	if err != nil {
		return 0, err
	}
	var prs []struct {
		Number int `json:"number"`
	}
	if err := json.Unmarshal([]byte(out), &prs); err != nil {
		return 0, err
	}
	if len(prs) == 0 {
		return 0, nil
	}
	return prs[0].Number, nil
}

// upsertPR creates the PR from branch or retitles the open one, then turns
// on auto-merge (squash): the ruleset's required checks gate the merge.
func (g *github) upsertPR(branch, title, body string) error {
	n, err := g.openPR(branch)
	if err != nil {
		return err
	}
	if n == 0 {
		if _, err := g.write(g.prs, "create PR: "+title, body,
			"pr", "create", "--base", baseBranch, "--head", branch, "--title", title, "--body-file", "-"); err != nil {
			return err
		}
	} else if _, err := g.write(g.prs, fmt.Sprintf("update PR #%d: %s", n, title), body,
		"pr", "edit", fmt.Sprint(n), "--title", title, "--body-file", "-"); err != nil {
		return err
	}
	_, err = g.write(g.prs, "enable auto-merge (squash) on "+branch, "",
		"pr", "merge", branch, "--auto", "--squash", "--delete-branch")
	return err
}

// closePR closes the open PR from branch, if any, with a comment.
func (g *github) closePR(branch, comment string) error {
	n, err := g.openPR(branch)
	if err != nil || n == 0 {
		return err
	}
	_, err = g.write(g.prs, fmt.Sprintf("close PR #%d", n), "",
		"pr", "close", fmt.Sprint(n), "--comment", comment, "--delete-branch")
	return err
}
