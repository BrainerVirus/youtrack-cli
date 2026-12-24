// Command upstream keeps ytrack current with what it depends on: the Go
// toolchain, the next majors of key modules, YouTrack releases, the REST API
// description of youtrack.jetbrains.com, and the Rust compiler and cosign that
// build and sign releases. It proposes the safe changes as PRs that merge themselves once
// CI passes, opens one issue per signal for everything a human must look at,
// and tracks CI failures on main and the automation branches.
// docs/automation.md describes the decisions and the workflows.
//
//	go run ./scripts/upstream check [--plan FILE] [--dry-run]
//	go run ./scripts/upstream publish --plan FILE [--dry-run]
//	go run ./scripts/upstream ci-result --workflow W --branch B --conclusion C --run-url U
//	go run ./scripts/upstream dependabot --pr-url U --update-type T --deps D --prev V --new V
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"time"
)

func main() {
	if err := run(os.Args[1:], os.Stdout, os.Stderr); err != nil {
		fmt.Fprintln(os.Stderr, "upstream:", err)
		os.Exit(1)
	}
}

func isCI() bool { return os.Getenv("CI") == "true" }

func run(args []string, stdout, stderr io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: upstream <check|publish|ci-result|dependabot> [flags]")
	}
	cmd, args := args[0], args[1:]
	fs := flag.NewFlagSet(cmd, flag.ContinueOnError)
	fs.SetOutput(stderr)
	root := fs.String("root", ".", "repository root")
	dryRun := fs.Bool("dry-run", !isCI(), "print what would happen and change nothing (the default outside CI)")
	logf := func(format string, a ...any) { fmt.Fprintf(stdout, format+"\n", a...) }
	gh := func() *github {
		return &github{
			issues: execRunner{dir: *root, env: issuesTokenEnv()},
			prs:    execRunner{dir: *root},
			repo:   os.Getenv("GITHUB_REPOSITORY"),
			dryRun: *dryRun,
			log:    logf,
		}
	}

	switch cmd {
	case "check":
		planFile := fs.String("plan", "", "write the plan as JSON to this file")
		if err := fs.Parse(args); err != nil {
			return err
		}
		pins, err := readPins(*root)
		if err != nil {
			return err
		}
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
		defer cancel()
		p := buildPlan(pins, gather(ctx, defaultEndpoints(os.Getenv("GITHUB_TOKEN")), pins))
		printPlan(stdout, p)
		if *planFile != "" {
			return writeJSON(*planFile, p)
		}
		return nil

	case "publish":
		planFile := fs.String("plan", "", "the plan check wrote (required)")
		if err := fs.Parse(args); err != nil {
			return err
		}
		var p Plan
		if err := readJSON(*planFile, &p); err != nil {
			return err
		}
		git := gitOps{r: execRunner{dir: *root}, root: *root, dryRun: *dryRun, log: logf}
		return publish(gh(), git, p, runURL())

	case "ci-result":
		workflow := fs.String("workflow", "CI", "name of the workflow that completed")
		branch := fs.String("branch", "", "head branch of the run")
		conclusion := fs.String("conclusion", "", "conclusion of the run")
		url := fs.String("run-url", "", "URL of the run")
		if err := fs.Parse(args); err != nil {
			return err
		}
		return ciResult(gh(), *workflow, *branch, *conclusion, *url)

	case "dependabot":
		prURL := fs.String("pr-url", "", "the Dependabot PR")
		updateType := fs.String("update-type", "", "dependabot/fetch-metadata's update-type")
		deps := fs.String("deps", "", "dependabot/fetch-metadata's dependency-names")
		prev := fs.String("prev", "", "dependabot/fetch-metadata's previous-version")
		next := fs.String("new", "", "dependabot/fetch-metadata's new-version")
		if err := fs.Parse(args); err != nil {
			return err
		}
		if *prURL == "" {
			return errors.New("dependabot: --pr-url is required")
		}
		return dependabot(gh(), *prURL, *updateType, *deps, *prev, *next)
	}
	return fmt.Errorf("unknown command %q", cmd)
}

// gather asks every upstream; a failing one is recorded, never fatal.
func gather(ctx context.Context, e endpoints, pins Pins) inputs {
	in := inputs{Majors: map[string]moduleMajor{}}
	in.Go, in.GoErr = e.goReleases(ctx)
	in.YouTrack, in.YouTrackErr = e.youtrackRelease(ctx)
	for _, k := range keyModules {
		rel, next, ok, err := e.moduleMajor(ctx, k.path, pins.Modules[k.path])
		switch {
		case err != nil:
			in.MajorErrs = append(in.MajorErrs, fmt.Errorf("%s: %w", k.path, err))
		case ok:
			in.Majors[k.path] = moduleMajor{Path: next, Release: rel}
		}
	}
	in.Rust, in.RustErr = e.githubReleases(ctx, "rust-lang/rust")
	in.Cosign, in.CosignErr = e.githubReleases(ctx, "sigstore/cosign")
	in.OpenAPI, in.OpenAPIE = e.get(ctx, e.OpenAPI, false)
	return in
}

func printPlan(w io.Writer, p Plan) {
	fmt.Fprintln(w, "Upstream plan")
	for _, l := range p.Lines {
		fmt.Fprintln(w, "  "+l)
	}
	for _, pr := range p.PRs {
		fmt.Fprintf(w, "PR %s: %s\n", pr.Branch, pr.Title)
	}
	for _, r := range p.Reviews {
		fmt.Fprintf(w, "Issue (once per item and version): %s\n", r.Title)
	}
}

// issuesTokenEnv lets issue writes use UPSTREAM_ISSUES_TOKEN (the
// workflow's GITHUB_TOKEN) while PR writes use GH_TOKEN (the PAT).
func issuesTokenEnv() []string {
	if t := os.Getenv("UPSTREAM_ISSUES_TOKEN"); t != "" {
		return []string{"GH_TOKEN=" + t}
	}
	return nil
}

func runURL() string {
	s, r, id := os.Getenv("GITHUB_SERVER_URL"), os.Getenv("GITHUB_REPOSITORY"), os.Getenv("GITHUB_RUN_ID")
	if s == "" || r == "" || id == "" {
		return "(local run)"
	}
	return s + "/" + r + "/actions/runs/" + id
}

func writeJSON(path string, v any) error {
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, append(b, '\n'), 0o600) //nolint:gosec // G703: the maintainer's --plan flag names the file
}

func readJSON(path string, v any) error {
	if path == "" {
		return errors.New("no plan file given")
	}
	b, err := os.ReadFile(path) //nolint:gosec // G703: the maintainer's --plan flag names the file
	if err != nil {
		return err
	}
	return json.Unmarshal(b, v)
}
