package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/contract"
)

// The branches of the PRs the tool opens; one per signal, force-pushed.
const (
	branchGo       = "upstream/go-toolchain"
	branchSnapshot = "upstream/openapi-snapshot"
)

// Item names in plans and issue markers.
const (
	itemGo       = "go"
	itemYouTrack = "youtrack"
	itemOpenAPI  = "openapi"
	itemRust     = "rust"
	itemCosign   = "cosign"
)

// inputs is what the upstreams answered; a nil error field means the
// source loaded. Errors are kept per source so one outage hides nothing else.
type inputs struct {
	Go          []release
	GoErr       error
	YouTrack    release
	YouTrackErr error
	// Majors maps a key module to its next major's latest release, when
	// that major exists.
	Majors    map[string]moduleMajor
	MajorErrs []error
	Rust      []release
	RustErr   error
	Cosign    []release
	CosignErr error
	OpenAPI   []byte
	OpenAPIE  error
}

type moduleMajor struct {
	Path    string // the new module path, e.g. github.com/spf13/cobra/v2
	Release release
}

// Review is an issue for a human, opened once per Item and Version.
type Review struct {
	Item    string `json:"item"`
	Version string `json:"version"`
	Title   string `json:"title"`
	Body    string `json:"body"`
}

// PR is a change the tool proposes on its own branch, auto-merged (squash)
// once CI passes. Files maps repository paths to their new content.
type PR struct {
	Branch string            `json:"branch"`
	Title  string            `json:"title"`
	Body   string            `json:"body"`
	Files  map[string]string `json:"files"`
}

// Plan is what check decided; publish acts on it.
type Plan struct {
	Pins    Pins     `json:"pins"`
	Lines   []string `json:"lines"` // one human-readable line per decision
	Reviews []Review `json:"reviews,omitempty"`
	PRs     []PR     `json:"prs,omitempty"`
	// ClosePRs are the branches whose signal was checked and is gone: an
	// open PR from them is stale.
	ClosePRs []string `json:"closePRs,omitempty"`
	Errors   []string `json:"errors,omitempty"`
}

func (p *Plan) linef(format string, a ...any) { p.Lines = append(p.Lines, fmt.Sprintf(format, a...)) }

func (p *Plan) fail(what string, err error) {
	p.Errors = append(p.Errors, what+": "+err.Error())
	p.linef("%-12s error: %v", what, err)
}

// buildPlan decides every signal. Pure: no I/O, no clock.
func buildPlan(pins Pins, in inputs) Plan {
	p := Plan{Pins: pins}
	decideGo(&p, in)
	decideYouTrack(&p, in)
	decideMajors(&p, in)
	decideReleaseTool(&p, rustTool, pins.Rust, in.Rust, in.RustErr)
	decideReleaseTool(&p, cosignTool, pins.Cosign, in.Cosign, in.CosignErr)
	decideOpenAPI(&p, in)
	return p
}

func versions(rs []release) (out []version, byRaw map[string]release) {
	byRaw = map[string]release{}
	for _, r := range rs {
		if v, ok := parseVersion(r.Version); ok {
			out = append(out, v)
			byRaw[v.raw] = r
		}
	}
	return out, byRaw
}

// decideGo: a patch of the toolchain line is a PR; a new minor or major is
// an issue (a new Go release changes vet, the standard library and the
// supported platforms, so a human moves to it).
func decideGo(p *Plan, in inputs) {
	if in.GoErr != nil {
		p.fail(itemGo, in.GoErr)
		return
	}
	cur, ok := parseVersion(p.Pins.Go)
	if !ok {
		p.fail(itemGo, fmt.Errorf("cannot parse the pinned toolchain %q", p.Pins.Go))
		return
	}
	avail, byRaw := versions(in.Go)
	ups := newest(cur, avail)
	if v, ok := ups[changePatch]; ok {
		to := v.plain()
		p.PRs = append(p.PRs, PR{
			Branch: branchGo,
			Title:  "build(deps): go " + to + " toolchain",
			Body: fmt.Sprintf("Go %s is out; this moves go.mod's `toolchain` line from go%s to go%s, which CI (setup-go reads go.mod) and the program `go install` builds use.\n\n"+
				"Release notes: %s\n\nOpened by the daily `upstream` workflow (docs/automation.md); it merges itself (squash) once CI passes.\n",
				to, cur.plain(), to, byRaw[v.raw].URL),
			Files: map[string]string{fileGoMod: bumpToolchain(p.Pins.GoMod, to)},
		})
		p.linef("%-12s %s -> %s: PR on %s", itemGo, cur.plain(), to, branchGo)
	} else {
		p.ClosePRs = append(p.ClosePRs, branchGo)
	}
	for _, k := range []change{changeMinor, changeMajor} {
		v, ok := ups[k]
		if !ok {
			continue
		}
		p.Reviews = append(p.Reviews, Review{
			Item: itemGo, Version: v.line(),
			Title: fmt.Sprintf("Go %s released: move ytrack's toolchain by hand", v.line()),
			Body: fmt.Sprintf("Go **%s** is out (a new %s release; ytrack builds with go%s).\n\n"+
				"The pipeline bumps only patch releases of go.mod's `toolchain` line. Read the release notes, then raise `toolchain` (and `go` when ytrack should need the new release) in a PR; `make lint` and `make test` show what changed.\n\n"+
				"- %s\n- https://go.dev/doc/go%s\n",
				v.plain(), k, cur.plain(), byRaw[v.raw].URL, v.line()),
		})
		p.linef("%-12s %s: review issue (%s)", itemGo, v.line(), k)
	}
	if len(ups) == 0 {
		p.linef("%-12s %s: up to date", itemGo, cur.plain())
	}
}

// decideYouTrack opens one issue per YouTrack release line.
func decideYouTrack(p *Plan, in inputs) {
	if in.YouTrackErr != nil {
		p.fail(itemYouTrack, in.YouTrackErr)
		return
	}
	r := in.YouTrack
	var b strings.Builder
	fmt.Fprintf(&b, "YouTrack **%s** (build %s, %s) is the latest YouTrack Server release.\n\n", r.Version, r.Build, r.Date)
	fmt.Fprintf(&b, "- Release notes: %s\n- What's new: https://www.jetbrains.com/youtrack/whatsnew/\n", r.URL)
	if r.Image != "" {
		fmt.Fprintf(&b, "- Docker image: `%s`\n", r.Image)
	}
	b.WriteString("\nCheck ytrack against it:\n\n" +
		"1. Run the `OpenAPI contract` workflow (`gh workflow run openapi-contract.yml`); YouTrack Cloud moves to a new line before Server does.\n" +
		"2. Run the integration suite against an instance on this version: `make it YTRACK_IT_PROJECT=<short>` (docs/integration-tests.md). CI cannot: the suite needs a live instance and a token, and YouTrack Server has no public one.\n" +
		"3. Read the notes for REST API changes and for features ytrack could expose; close this issue when done.\n")
	p.Reviews = append(p.Reviews, Review{
		Item: itemYouTrack, Version: r.Version,
		Title: fmt.Sprintf("YouTrack %s released: check ytrack against it", r.Version),
		Body:  b.String(),
	})
	p.linef("%-12s %s (build %s): review issue", itemYouTrack, r.Version, r.Build)
}

// decideMajors opens one issue per new major of a key module.
func decideMajors(p *Plan, in inputs) {
	for _, err := range in.MajorErrs {
		p.fail("modules", err)
	}
	for _, k := range keyModules {
		m, ok := in.Majors[k.path]
		if !ok {
			continue
		}
		major := m.Path[strings.LastIndex(m.Path, "/")+1:]
		var b strings.Builder
		fmt.Fprintf(&b, "`%s` has a new major version: **%s** (`%s`); %s requires `%s %s`.\n\n", m.Path, m.Release.Version, m.Path, k.file, k.path, p.Pins.Modules[k.path])
		b.WriteString("A new major is a new module path, which Dependabot never proposes. Read the release notes for breaking changes, then decide whether ytrack should move to it (a normal PR that changes the imports).\n\n")
		fmt.Fprintf(&b, "- %s\n", m.Release.URL)
		if repo, ok := strings.CutPrefix(k.path, "github.com/"); ok {
			parts := strings.SplitN(repo, "/", 3)
			if len(parts) >= 2 {
				fmt.Fprintf(&b, "- https://github.com/%s/%s/releases\n", parts[0], parts[1])
			}
		}
		p.Reviews = append(p.Reviews, Review{
			Item: m.Path, Version: major,
			Title: fmt.Sprintf("%s released: new major of a ytrack dependency", m.Path),
			Body:  b.String(),
		})
		p.linef("%-12s %s %s: review issue (major)", "modules", m.Path, m.Release.Version)
	}
}

// releaseTool is a program every release depends on, pinned to an exact version.
type releaseTool struct {
	item, name string
	file       string // where the pin is
	why        string // why a person moves the pin
	how        string // what to do once the notes are read
}

var (
	rustTool = releaseTool{
		item: itemRust, name: "Rust", file: fileRust,
		why: "It compiles every ytrack release, and some stable versions had miscompilations that a later patch fixed (the comment in that file names them), so it is never bumped automatically.",
		how: "Read the notes and the open regressions, wait for the first patch release if there is doubt, then change `channel` in a PR: CI runs `make lint` and `make test`, and the Build workflow builds and runs every platform.",
	}
	cosignTool = releaseTool{
		item: itemCosign, name: "cosign", file: fileRelease,
		why: "It signs every release, and every installed ytrack must accept that signature, so it is never bumped automatically.",
		how: "Read the notes, change the exact version by hand, then publish a release candidate (`make release VERSION=vX.Y.Z-rc.1`) and install it with `ytrack upgrade --version`.",
	}
)

// decideReleaseTool opens one issue for the newest release above the pin,
// whatever kind of release it is.
func decideReleaseTool(p *Plan, t releaseTool, pinned string, rs []release, err error) {
	if err != nil {
		p.fail(t.item, err)
		return
	}
	cur, ok := parseVersion(pinned)
	if !ok {
		p.fail(t.item, fmt.Errorf("cannot parse the pinned version %q", pinned))
		return
	}
	avail, byRaw := versions(rs)
	var top *version
	for i := range avail {
		if avail[i].compare(cur) > 0 && (top == nil || avail[i].compare(*top) > 0) {
			top = &avail[i]
		}
	}
	if top == nil {
		p.linef("%-12s %s: up to date", t.item, pinned)
		return
	}
	r := byRaw[top.raw]
	p.Reviews = append(p.Reviews, Review{
		Item: t.item, Version: top.raw,
		Title: fmt.Sprintf("%s %s released: release toolchain update needs review", t.name, top.raw),
		Body: fmt.Sprintf("%s **%s** is out (a %s release; `%s` pins `%s`).\n\n%s\n\n%s\n\n- %s\n%s",
			t.name, top.raw, classify(cur, *top), t.file, pinned, t.why, t.how, r.URL, notesBlock(r.Notes)),
	})
	p.linef("%-12s %s -> %s: review issue (release toolchain)", t.item, pinned, top.raw)
}

// decideOpenAPI compares youtrack.jetbrains.com's description with the
// committed snapshot: changes that leave everything ytrack uses in place
// refresh the snapshot in a PR; a change that removes or deprecates
// something ytrack uses opens an issue and leaves the snapshot alone.
func decideOpenAPI(p *Plan, in inputs) {
	if in.OpenAPIE != nil {
		p.fail(itemOpenAPI, in.OpenAPIE)
		return
	}
	uses, err := contract.LoadUses(p.Pins.Contract)
	if err != nil {
		p.fail(itemOpenAPI, err)
		return
	}
	now, err := contract.Take(in.OpenAPI, uses.Types)
	if err != nil {
		p.fail(itemOpenAPI, err)
		return
	}
	var before contract.Snapshot
	if err := json.Unmarshal(p.Pins.Snapshot, &before); err != nil {
		p.fail(itemOpenAPI, fmt.Errorf("%s: %w", fileSnapshot, err))
		return
	}
	changes := contract.Diff(before, now)
	var affected []contract.Change
	for _, c := range changes {
		if uses.Affects(c) {
			affected = append(affected, c)
		}
	}
	report := strings.Replace(contract.Markdown("youtrack.jetbrains.com", before, now, changes),
		" Informational only: the contract check above decides pass or fail.", "", 1)
	if len(affected) > 0 {
		var items []string
		var b strings.Builder
		fmt.Fprintf(&b, "youtrack.jetbrains.com's REST API description (%s) removes or deprecates %d item(s) that `api/contract/youtrack-contract.json` says ytrack uses:\n\n", now.Version, len(affected))
		for _, c := range affected {
			items = append(items, c.Kind+" "+c.Item)
			fmt.Fprintf(&b, "- %s: `%s`\n", c.Kind, c.Item)
		}
		b.WriteString("\nThe snapshot is not refreshed while this is open. Decide per item whether ytrack must change or the contract entry is stale, fix it, then refresh the snapshot (CONTRIBUTING.md, \"The REST contract\"). A removed item also fails the weekly `OpenAPI contract` check, whose `api-drift` issue tracks the live breakage; a deprecated one only shows here.\n\n")
		b.WriteString("<details><summary>Every change since the snapshot</summary>\n\n" + report + "\n</details>\n")
		sum := sha256.Sum256([]byte(strings.Join(items, "\n")))
		p.Reviews = append(p.Reviews, Review{
			Item: itemOpenAPI, Version: now.Version + "-" + hex.EncodeToString(sum[:4]),
			Title: fmt.Sprintf("YouTrack REST API %s: %d change(s) to what ytrack uses", now.Version, len(affected)),
			Body:  b.String(),
		})
		p.ClosePRs = append(p.ClosePRs, branchSnapshot)
		p.linef("%-12s %s: %d change(s), %d affect ytrack: review issue", itemOpenAPI, now.Version, len(changes), len(affected))
		return
	}
	want, err := now.JSON()
	if err != nil {
		p.fail(itemOpenAPI, err)
		return
	}
	if bytes.Equal(want, p.Pins.Snapshot) {
		p.ClosePRs = append(p.ClosePRs, branchSnapshot)
		p.linef("%-12s %s: snapshot up to date", itemOpenAPI, now.Version)
		return
	}
	p.PRs = append(p.PRs, PR{
		Branch: branchSnapshot,
		Title:  "chore(contract): refresh the openapi snapshot to youtrack " + now.Version,
		Body: "youtrack.jetbrains.com's REST API description changed, and nothing ytrack uses was removed or deprecated, so this refreshes `" + fileSnapshot + "`.\n\n" +
			report + "\nOpened by the daily `upstream` workflow (docs/automation.md); it merges itself (squash) once CI passes.\n",
		Files: map[string]string{fileSnapshot: string(want)},
	})
	p.linef("%-12s %s: %d additive change(s): PR on %s", itemOpenAPI, now.Version, len(changes), branchSnapshot)
}

// maxNotes bounds the release notes copied into an issue.
const maxNotes = 4000

func notesBlock(notes string) string {
	notes = strings.TrimSpace(strings.ReplaceAll(notes, "\r\n", "\n"))
	if notes == "" {
		return ""
	}
	if len(notes) > maxNotes {
		cut := strings.LastIndex(notes[:maxNotes], "\n")
		if cut <= 0 {
			cut = maxNotes
		}
		notes = strings.TrimSpace(notes[:cut]) + "\n\n…(trimmed; see the release page)"
	}
	return "\n<details><summary>Release notes</summary>\n\n" + notes + "\n\n</details>\n"
}
