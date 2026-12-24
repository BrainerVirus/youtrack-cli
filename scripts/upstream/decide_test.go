package main

import (
	"bytes"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/contract"
)

const testGoMod = "module example\n\ngo 1.27.3\n\ntoolchain go1.27.5\n\nrequire github.com/spf13/cobra v1.10.2\n"

// A contract that uses GET /issues, Issue.summary (read) and Issue.tags
// (written).
const (
	testContract = `{"endpoints":[{"method":"GET","path":"/issues"}],
"types":{"Issue":{"id":[],"summary":[]}},"writes":{"Issue":["tags"]}}`
)

func openAPI(version, paths, issueProps string) []byte {
	return []byte(`{"info":{"version":"` + version + `"},"paths":{` + paths + `},
"components":{"schemas":{"Issue":{"properties":{` + issueProps + `}}}}}`)
}

// baseline is the description the test snapshot digests.
var baseline = openAPI("2026.3", `"/issues":{"get":{},"post":{}}`, `"id":{},"summary":{},"tags":{},"votes":{}`)

func testPins() Pins {
	uses, err := contract.LoadUses([]byte(testContract))
	if err != nil {
		panic(err)
	}
	s, err := contract.Take(baseline, uses.Types)
	if err != nil {
		panic(err)
	}
	snap, err := s.JSON()
	if err != nil {
		panic(err)
	}
	return Pins{
		Go: "1.27.5", GoMod: testGoMod,
		Modules: map[string]string{"github.com/spf13/cobra": "v1.10.2"},
		Rust:    "1.100.1", Cosign: "v3.1.6",
		Contract: []byte(testContract), Snapshot: snap,
	}
}

// testInputs answers "nothing new" from every upstream.
func testInputs() inputs {
	return inputs{
		Go:       []release{{Version: "1.27.5"}, {Version: "1.26.12"}},
		YouTrack: release{Version: "2026.3", Build: "21549", Date: "2026-12-08", URL: "https://notes"},
		Majors:   map[string]moduleMajor{},
		Rust:     []release{{Version: "1.100.1"}, {Version: "1.99.1"}},
		Cosign:   []release{{Version: "v3.1.6"}},
		OpenAPI:  baseline,
	}
}

func titles(rs []Review) []string {
	var out []string
	for _, r := range rs {
		out = append(out, r.Title)
	}
	return out
}

func TestQuietUpstreamsOnlyNoticeTheYouTrackLine(t *testing.T) {
	p := buildPlan(testPins(), testInputs())
	if len(p.PRs) != 0 || len(p.Errors) != 0 {
		t.Errorf("PRs %+v, errors %v; want none", p.PRs, p.Errors)
	}
	if got := titles(p.Reviews); len(got) != 1 || !strings.Contains(got[0], "YouTrack 2026.3 released") {
		t.Errorf("reviews = %v, want only the YouTrack line", got)
	}
	// Both PR signals were checked and are absent: stale PRs close.
	if want := []string{branchGo, branchSnapshot}; !slices.Equal(p.ClosePRs, want) {
		t.Errorf("ClosePRs = %v, want %v", p.ClosePRs, want)
	}
}

func TestGoPatchIsAPRAndMinorIsAnIssue(t *testing.T) {
	in := testInputs()
	in.Go = []release{{Version: "1.28.1", URL: "https://go/1.28.1"}, {Version: "1.28.0"}, {Version: "1.27.6", URL: "https://go/1.27.6"}}
	p := buildPlan(testPins(), in)
	if len(p.PRs) != 1 || p.PRs[0].Branch != branchGo {
		t.Fatalf("PRs = %+v, want one on %s", p.PRs, branchGo)
	}
	pr := p.PRs[0]
	if pr.Title != "build(deps): go 1.27.6 toolchain" {
		t.Errorf("title %q", pr.Title)
	}
	if got := pr.Files[fileGoMod]; !strings.Contains(got, "\ntoolchain go1.27.6\n") || !strings.Contains(got, "\ngo 1.27.3\n") {
		t.Errorf("go.mod becomes:\n%s", got)
	}
	if slices.Contains(p.ClosePRs, branchGo) {
		t.Error("the Go PR is both proposed and closed")
	}
	var goReview *Review
	for i := range p.Reviews {
		if p.Reviews[i].Item == itemGo {
			goReview = &p.Reviews[i]
		}
	}
	if goReview == nil || goReview.Version != "1.28" || !strings.Contains(goReview.Body, "https://go/1.28.1") {
		t.Errorf("Go review = %+v, want the 1.28 line with the newest 1.28 notes", goReview)
	}
}

func TestBumpToolchainAddsALineWhenMissing(t *testing.T) {
	got := bumpToolchain("module m\n\ngo 1.27.3\n\nrequire x v1.0.0\n", "1.27.6")
	if want := "module m\n\ngo 1.27.3\n\ntoolchain go1.27.6\n\nrequire x v1.0.0\n"; got != want {
		t.Errorf("bumpToolchain = %q, want %q", got, want)
	}
}

func TestModuleMajorsReleaseToolsAndErrorsAreIssues(t *testing.T) {
	in := testInputs()
	in.Majors["github.com/spf13/cobra"] = moduleMajor{Path: "github.com/spf13/cobra/v2", Release: release{Version: "v2.0.1", URL: "https://pkg.go.dev/x"}}
	in.Rust = []release{{Version: "1.101.0", URL: "https://rust/1.101.0", Notes: "big notes"}, {Version: "1.100.2"}, {Version: "1.100.1"}}
	in.CosignErr = errors.New("rate limited")
	p := buildPlan(testPins(), in)
	byItem := map[string]Review{}
	for _, r := range p.Reviews {
		byItem[r.Item] = r
	}
	cobra := byItem["github.com/spf13/cobra/v2"]
	if cobra.Version != "v2" || !strings.Contains(cobra.Body, "https://github.com/spf13/cobra/releases") {
		t.Errorf("cobra review = %+v", cobra)
	}
	rust := byItem[itemRust]
	for _, s := range []string{"big notes", "https://rust/1.101.0", "`rust-toolchain.toml` pins `1.100.1`", "never bumped automatically"} {
		if rust.Version != "1.101.0" || !strings.Contains(rust.Body, s) {
			t.Errorf("rust review misses %q: %+v", s, rust)
		}
	}
	if len(p.Errors) != 1 || !strings.Contains(p.Errors[0], "cosign: rate limited") {
		t.Errorf("errors = %v, want the cosign outage", p.Errors)
	}
}

func TestAdditiveOpenAPIChangesRefreshTheSnapshotInAPR(t *testing.T) {
	in := testInputs()
	// New operation and attribute, and a removed attribute ytrack never uses.
	in.OpenAPI = openAPI("2026.4", `"/issues":{"get":{},"post":{}},"/issues/{id}/pins":{"get":{}}`,
		`"id":{},"summary":{},"tags":{},"pinned":{}`)
	p := buildPlan(testPins(), in)
	if len(p.PRs) != 1 || p.PRs[0].Branch != branchSnapshot {
		t.Fatalf("PRs = %+v, want the snapshot refresh", p.PRs)
	}
	pr := p.PRs[0]
	if pr.Title != "chore(contract): refresh the openapi snapshot to youtrack 2026.4" {
		t.Errorf("title %q", pr.Title)
	}
	for _, s := range []string{"- new: `GET /issues/{id}/pins`", "- new: `Issue.pinned`", "- removed: `Issue.votes`"} {
		if !strings.Contains(pr.Body, s) {
			t.Errorf("PR body misses %q:\n%s", s, pr.Body)
		}
	}
	snap := pr.Files[fileSnapshot]
	if !strings.Contains(snap, `"version": "2026.4"`) || !strings.Contains(snap, `"pinned"`) || !strings.HasSuffix(snap, "}\n") {
		t.Errorf("snapshot:\n%s", snap)
	}
	for _, r := range p.Reviews {
		if r.Item == itemOpenAPI {
			t.Errorf("an additive change opened an issue: %+v", r)
		}
	}
}

func TestRemovedOrDeprecatedUsesOpenAnIssueNotAPR(t *testing.T) {
	in := testInputs()
	// summary (read) gone, tags (written) deprecated, GET /issues deprecated.
	in.OpenAPI = openAPI("2026.4", `"/issues":{"get":{"deprecated":true},"post":{}}`,
		`"id":{},"tags":{"deprecated":true},"votes":{}`)
	p := buildPlan(testPins(), in)
	if len(p.PRs) != 0 || !slices.Contains(p.ClosePRs, branchSnapshot) {
		t.Errorf("PRs %+v, ClosePRs %v: want no snapshot PR and a stale one closed", p.PRs, p.ClosePRs)
	}
	var r *Review
	for i := range p.Reviews {
		if p.Reviews[i].Item == itemOpenAPI {
			r = &p.Reviews[i]
		}
	}
	if r == nil {
		t.Fatal("no openapi issue")
	}
	if !strings.HasPrefix(r.Version, "2026.4-") || !strings.Contains(r.Title, "3 change(s) to what ytrack uses") {
		t.Errorf("issue %q (key version %q)", r.Title, r.Version)
	}
	for _, s := range []string{"- removed: `Issue.summary`", "- deprecated: `Issue.tags`", "- deprecated: `GET /issues`"} {
		if !strings.Contains(r.Body, s) {
			t.Errorf("issue body misses %q:\n%s", s, r.Body)
		}
	}
	// The same affected set keys the same issue; a different one a new issue.
	again := buildPlan(testPins(), in)
	in.OpenAPI = openAPI("2026.4", `"/issues":{"get":{},"post":{}}`, `"id":{},"summary":{},"tags":{"deprecated":true}`)
	other := buildPlan(testPins(), in)
	keyOf := func(p Plan) string {
		for _, r := range p.Reviews {
			if r.Item == itemOpenAPI {
				return r.Version
			}
		}
		return ""
	}
	if keyOf(again) != r.Version || keyOf(other) == r.Version || keyOf(other) == "" {
		t.Errorf("keys: first %q, rerun %q, other set %q", r.Version, keyOf(again), keyOf(other))
	}
}

func TestBrokenDescriptionIsAnError(t *testing.T) {
	in := testInputs()
	in.OpenAPI = []byte("{")
	p := buildPlan(testPins(), in)
	if len(p.Errors) != 1 || slices.Contains(p.ClosePRs, branchSnapshot) {
		t.Errorf("errors %v, ClosePRs %v: want an error and the snapshot PR left alone", p.Errors, p.ClosePRs)
	}
}

func TestReadPinsReadsTheRepository(t *testing.T) {
	p, err := readPins("../..")
	if err != nil {
		t.Fatal(err)
	}
	for name, v := range map[string]string{"go": p.Go, "rust": p.Rust, "cosign": p.Cosign} {
		if _, ok := parseVersion(v); !ok {
			t.Errorf("%s pin %q does not parse", name, v)
		}
	}
	for _, k := range keyModules {
		if p.Modules[k.path] == "" {
			t.Errorf("no version for %s", k.path)
		}
	}
	if len(p.Snapshot) == 0 || len(p.Contract) == 0 {
		t.Error("the contract files were not read")
	}
}

// A Windows checkout with core.autocrlf turns every LF into CRLF; the pins
// must read the same as from an LF checkout.
func TestReadPinsToleratesCRLF(t *testing.T) {
	want, err := readPins("../..")
	if err != nil {
		t.Fatal(err)
	}
	root := t.TempDir()
	for _, name := range []string{fileGoMod, fileToolsGoMod, fileRelease, fileRust, fileContract, fileSnapshot} {
		b, err := os.ReadFile(filepath.Join("../..", filepath.FromSlash(name)))
		if err != nil {
			t.Fatal(err)
		}
		b = bytes.ReplaceAll(bytes.ReplaceAll(b, []byte("\r\n"), []byte("\n")), []byte("\n"), []byte("\r\n"))
		dst := filepath.Join(root, filepath.FromSlash(name))
		if err := os.MkdirAll(filepath.Dir(dst), 0o750); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(dst, b, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got, err := readPins(root)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("CRLF pins differ:\n got %+v\nwant %+v", got, want)
	}
}

func TestDependabotVerdict(t *testing.T) {
	for _, tc := range []struct {
		updateType, deps string
		merge            bool
	}{
		{"version-update:semver-patch", "golang.org/x/net", true},
		{"version-update:semver-minor", "actions/checkout, actions/setup-go", true},
		{"version-update:semver-major", "actions/checkout", false},
		{"version-update:semver-minor", "actions/checkout, sigstore/cosign-installer", false},
		{"version-update:semver-minor", "serde, rustls-pki-types", true},
		{"version-update:semver-minor", "sigstore-tuf, sigstore-verify", false},
		{"version-update:semver-patch", "rustls", false},
		{"version-update:semver-patch", "aws-lc-rs", false},
		{"version-update:semver-minor", "serde, ureq", false},
		{"", "github.com/x/y", false},
	} {
		if merge, reason := dependabotVerdict(tc.updateType, tc.deps); merge != tc.merge || reason == "" {
			t.Errorf("dependabotVerdict(%q, %q) = %v, %q", tc.updateType, tc.deps, merge, reason)
		}
	}
}
