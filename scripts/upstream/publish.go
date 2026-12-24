package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
)

// gitOps commits a PR's files on its branch and force-pushes it.
type gitOps struct {
	r      runner
	root   string
	dryRun bool
	log    func(format string, a ...any)
}

func (g gitOps) git(args ...string) (string, error) {
	out, err := g.r.run("", "git", args...)
	return strings.TrimSpace(out), err
}

// push writes pr's files on a fresh pr.Branch from base, commits them and
// force-pushes, unless the remote branch already holds the same tree: a
// rerun with nothing new must not restart CI or reset auto-merge. It leaves
// the checkout detached at base.
func (g gitOps) push(base string, pr PR) error {
	paths := make([]string, 0, len(pr.Files))
	for path := range pr.Files {
		paths = append(paths, path)
	}
	sort.Strings(paths)
	if g.dryRun {
		g.log("would commit %q on %s (%s) and force-push it", pr.Title, pr.Branch, strings.Join(paths, ", "))
		return nil
	}
	if _, err := g.git("checkout", "--quiet", "-B", pr.Branch, base); err != nil {
		return err
	}
	defer func() { _, _ = g.git("checkout", "--quiet", "--detach", base) }()
	for _, path := range paths {
		if err := os.WriteFile(filepath.Join(g.root, filepath.FromSlash(path)), []byte(pr.Files[path]), 0o600); err != nil {
			return err
		}
	}
	steps := [][]string{
		{"config", "user.name", "github-actions[bot]"},
		{"config", "user.email", "41898282+github-actions[bot]@users.noreply.github.com"},
		append([]string{"add", "--"}, paths...),
		{"commit", "--quiet", "-m", pr.Title},
	}
	for _, s := range steps {
		if _, err := g.git(s...); err != nil {
			return err
		}
	}
	tree, err := g.git("rev-parse", "HEAD^{tree}")
	if err != nil {
		return err
	}
	if _, err := g.git("fetch", "--quiet", "origin", pr.Branch); err == nil {
		if remote, err := g.git("rev-parse", "FETCH_HEAD^{tree}"); err == nil && remote == tree {
			g.log("%s already holds this change; not pushing", pr.Branch)
			return nil
		}
	}
	if _, err := g.git("push", "--quiet", "--force", "origin", "HEAD:refs/heads/"+pr.Branch); err != nil {
		return err
	}
	g.log("pushed %s: %s", pr.Branch, pr.Title)
	return nil
}

// publish acts on a plan: review issues, the PRs it proposes, and closing
// PRs whose signal is gone. It fails when the plan recorded a source that
// could not be checked, after doing everything else.
func publish(g *github, git gitOps, p Plan, runURL string) error {
	all, err := g.listIssues()
	if err != nil {
		return err
	}
	var errs []error
	for _, r := range p.Reviews {
		errs = append(errs, g.noticeReview(all, r))
	}
	base := ""
	if len(p.PRs) > 0 && !git.dryRun {
		if base, err = git.git("rev-parse", "HEAD"); err != nil {
			return errors.Join(append(errs, err)...)
		}
	}
	for _, pr := range p.PRs {
		if err := git.push(base, pr); err != nil {
			errs = append(errs, err)
			continue
		}
		errs = append(errs, g.upsertPR(pr.Branch, pr.Title, pr.Body))
	}
	for _, branch := range p.ClosePRs {
		if slices.ContainsFunc(p.PRs, func(pr PR) bool { return pr.Branch == branch }) {
			continue
		}
		errs = append(errs, g.closePR(branch, "Closing: the upstream change this proposed is no longer pending ("+runURL+")."))
	}
	if len(p.Errors) > 0 {
		errs = append(errs, fmt.Errorf("some upstreams could not be checked: %s", strings.Join(p.Errors, "; ")))
	}
	return errors.Join(errs...)
}

// watchedBranch says whether CI results on branch are tracked: main, and
// the branches whose PRs merge themselves.
func watchedBranch(branch string) bool {
	return branch == baseBranch || strings.HasPrefix(branch, "dependabot/") || strings.HasPrefix(branch, "upstream/")
}

// ciResult tracks a workflow on the watched branches: a failure upserts one
// break issue per workflow and branch, a later success closes it.
func ciResult(g *github, workflow, branch, conclusion, runURL string) error {
	if !watchedBranch(branch) {
		g.log("ignoring branch %q", branch)
		return nil
	}
	if conclusion != "failure" && conclusion != "success" {
		g.log("ignoring conclusion %q", conclusion)
		return nil
	}
	all, err := g.listIssues()
	if err != nil {
		return err
	}
	k := key{"break", "ci:" + workflow, branch}
	if conclusion == "success" {
		return g.resolveBreak(all, k, fmt.Sprintf("%s passed on `%s`: %s. Closing.", workflow, branch, runURL), runURL)
	}
	what := "Its PR does not merge itself while this fails. Fix the branch (or close the PR)."
	if branch == baseBranch {
		what = "main is red: fix it before the next release (`make release` runs the tests too)."
	}
	body := fmt.Sprintf("The `%s` workflow failed on `%s`: %s\n\n%s This issue closes itself when the workflow passes there again.\n",
		workflow, branch, runURL, what)
	return g.reportBreak(all, k, fmt.Sprintf("%s fails on %s", workflow, branch), body, runURL)
}

// reviewed are the dependencies whose updates always wait for a human, like the
// tool versions releases are built with: they sign releases, check those
// signatures, or carry every request and its token. A trailing * matches any
// ending. .github/dependabot.yml keeps them out of the grouped PRs.
var reviewed = []string{"sigstore/cosign-installer", "sigstore-*", "rustls", "aws-lc-rs", "ureq"}

func needsReview(dep string) bool {
	return slices.ContainsFunc(reviewed, func(r string) bool {
		if prefix, ok := strings.CutSuffix(r, "*"); ok {
			return strings.HasPrefix(dep, prefix)
		}
		return dep == r
	})
}

// dependabotVerdict decides a Dependabot PR: merge (patch or minor of
// anything but the reviewed dependencies) or review, with the reason.
func dependabotVerdict(updateType, deps string) (merge bool, reason string) {
	for _, d := range strings.Split(deps, ",") {
		if d = strings.TrimSpace(d); needsReview(d) {
			return false, "always reviewed: " + d
		}
	}
	switch updateType {
	case "version-update:semver-patch", "version-update:semver-minor":
		return true, updateType
	case "version-update:semver-major":
		return false, "major update"
	}
	return false, "update type " + orDash(updateType)
}

func orDash(s string) string {
	if s == "" {
		return "-"
	}
	return s
}

// dependabot approves and auto-merges (squash) a compatible Dependabot PR,
// or labels it needs-review; a major also gets one review issue per
// dependency and new major.
func dependabot(g *github, prURL, updateType, deps, prev, next string) error {
	merge, reason := dependabotVerdict(updateType, deps)
	if merge {
		if _, err := g.write(g.prs, "approve "+prURL, "", "pr", "review", prURL, "--approve",
			"--body", "Compatible update ("+reason+"): merges itself once CI passes."); err != nil {
			return err
		}
		_, err := g.write(g.prs, "enable auto-merge (squash) on "+prURL, "", "pr", "merge", prURL, "--auto", "--squash")
		return err
	}
	g.log("needs review: %s", reason)
	if _, err := g.write(g.prs, "label "+prURL+" "+labelNeeds, "", "pr", "edit", prURL, "--add-label", labelNeeds); err != nil {
		return err
	}
	if updateType != "version-update:semver-major" {
		return nil
	}
	all, err := g.listIssues()
	if err != nil {
		return err
	}
	major := next
	if v, ok := parseVersion(next); ok {
		major = fmt.Sprintf("v%d", v.major())
	}
	return g.noticeReview(all, Review{
		Item: "dependabot:" + deps, Version: major,
		Title: fmt.Sprintf("%s %s: major update needs review", deps, major),
		Body: fmt.Sprintf("Dependabot proposes a major update of `%s`: `%s` -> `%s`.\n\n- PR: %s\n\n"+
			"Majors never merge themselves. Read the release notes for breaking changes, then merge the PR (squash; its title is the release-notes line) or close it.\n",
			deps, orDash(prev), next, prURL),
	})
}
