package scripts

import (
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"gopkg.in/yaml.v3"
)

// The lint has one definition, the Makefile: CI's jobs and the local
// `workit check` (.workit/checks.json) run the same make targets, and the
// targets take their tools from tools/go.mod and rust-toolchain.toml. A local pass that CI then fails
// (PR #82: errorlint and gofumpt, run only by CI's golangci-lint action) is a
// sign that one side grew its own step; these tests catch that.

type workflow struct {
	Jobs map[string]struct {
		Steps []struct {
			Uses string `yaml:"uses"`
			Run  string `yaml:"run"`
		} `yaml:"steps"`
	} `yaml:"jobs"`
}

func readWorkflow(t *testing.T, name string) workflow {
	t.Helper()
	b, err := os.ReadFile("../.github/workflows/" + name)
	if err != nil {
		t.Fatal(err)
	}
	var w workflow
	if err := yaml.Unmarshal(b, &w); err != nil {
		t.Fatalf("%s: %v", name, err)
	}
	return w
}

// jobRuns returns the job's run steps and the actions it uses besides
// checkout, setup-go and rust-cache.
func jobRuns(t *testing.T, file, job string) (runs, actions []string) {
	t.Helper()
	j, ok := readWorkflow(t, file).Jobs[job]
	if !ok {
		t.Fatalf("%s: no job %q", file, job)
	}
	for _, s := range j.Steps {
		switch {
		case s.Run != "":
			runs = append(runs, strings.TrimSpace(s.Run))
		case strings.HasPrefix(s.Uses, "actions/checkout@"), strings.HasPrefix(s.Uses, "actions/setup-go@"), strings.HasPrefix(s.Uses, "Swatinem/rust-cache@"):
		default:
			actions = append(actions, s.Uses)
		}
	}
	return runs, actions
}

func TestLintParity(t *testing.T) {
	b, err := os.ReadFile("../.workit/checks.json")
	if err != nil {
		t.Fatal(err)
	}
	var cfg struct {
		Checks map[string][]string `json:"checks"`
	}
	if err := json.Unmarshal(b, &cfg); err != nil {
		t.Fatalf(".workit/checks.json: %v", err)
	}

	t.Run("given CI's lint job, it runs make lint and nothing else", func(t *testing.T) {
		runs, actions := jobRuns(t, "ci.yml", "lint")
		if !slices.Equal(runs, []string{"make lint"}) || len(actions) > 0 {
			t.Errorf("ci.yml lint job: runs %q, actions %q; want only `make lint` (add a lint step to the Makefile's lint target instead)", runs, actions)
		}
	})

	t.Run("given the workflow lint job, its own linting is make lint-workflows", func(t *testing.T) {
		runs, actions := jobRuns(t, "workflows.yml", "lint-workflows")
		if !slices.Equal(runs, []string{"make lint-workflows"}) {
			t.Errorf("workflows.yml lint-workflows job runs %q; want only `make lint-workflows`", runs)
		}
		for _, a := range actions {
			if !strings.HasPrefix(a, "zizmorcore/zizmor-action@") {
				t.Errorf("workflows.yml lint-workflows job uses %q; only zizmor (not a Go tool) may run outside the Makefile", a)
			}
		}
	})

	t.Run("given CI's vulnerability job, it runs make vulncheck and nothing else", func(t *testing.T) {
		runs, actions := jobRuns(t, "vulncheck.yml", "vulncheck")
		if !slices.Equal(runs, []string{"make vulncheck"}) || len(actions) > 0 {
			t.Errorf("vulncheck.yml runs %q, actions %q; want only `make vulncheck`", runs, actions)
		}
	})

	t.Run("given .workit/checks.json, its checks are the same make targets", func(t *testing.T) {
		for name, want := range map[string][]string{
			"lint":           {"make", "lint"},
			"lint-workflows": {"make", "lint-workflows"},
			"test":           {"make", "test"},
			"vulncheck":      {"make", "vulncheck"},
		} {
			if got := cfg.Checks[name]; !slices.Equal(got, want) {
				t.Errorf(".workit/checks.json %q is %q, want %q", name, got, want)
			}
		}
	})
}

// recipes returns the recipe lines of each Makefile target.
func recipes(t *testing.T) map[string][]string {
	t.Helper()
	b, err := os.ReadFile("../Makefile")
	if err != nil {
		t.Fatal(err)
	}
	rule := regexp.MustCompile(`^([a-z-]+):`)
	out := map[string][]string{}
	target := ""
	for line := range strings.SplitSeq(string(b), "\n") {
		if strings.HasPrefix(line, "\t") && target != "" {
			out[target] = append(out[target], strings.TrimSpace(line))
			continue
		}
		target = ""
		if m := rule.FindStringSubmatch(line); m != nil {
			target = m[1]
		}
	}
	return out
}

// CI's Windows runners have no make, so the test jobs name some commands
// themselves; they must be the ones the make targets run.
func TestCIRunsWhatTheTestTargetsRun(t *testing.T) {
	mk := recipes(t)
	expand := strings.NewReplacer("$(MANIFEST)", "--manifest-path rust/Cargo.toml", " $(ARGS)", "")
	recipe := func(target string) string { return expand.Replace(strings.Join(mk[target], "\n")) }

	runs, _ := jobRuns(t, "ci.yml", "test")
	for _, want := range []string{"make test-go", strings.ReplaceAll(recipe("test-go"), " -race", "")} {
		if !slices.Contains(runs, want) {
			t.Errorf("ci.yml test job runs %q, not %q", runs, want)
		}
	}
	runs, _ = jobRuns(t, "ci.yml", "rust")
	if want := recipe("test-rust"); !slices.Contains(runs, want) {
		t.Errorf("ci.yml rust job runs %q, not make test-rust's %q", runs, want)
	}
	runs, _ = jobRuns(t, "ci.yml", "parity")
	if want := recipe("parity"); want == "" || !strings.Contains(strings.Join(runs, "\n"), "\n"+want+" ") {
		t.Errorf("ci.yml parity job runs %q, not make parity's %q", runs, want)
	}
}

// CI splits the parity suite by test name, so every name must be in one half.
// The others write files for the build, or serve the benchmark.
func TestTheParityHalvesAreAll(t *testing.T) {
	b, err := os.ReadFile("../.github/workflows/ci.yml")
	if err != nil {
		t.Fatal(err)
	}
	var halves []*regexp.Regexp
	for _, m := range regexp.MustCompile(`half: \w+, tests: "([^"]+)"`).FindAllStringSubmatch(string(b), -1) {
		halves = append(halves, regexp.MustCompile(m[1]))
	}
	if len(halves) != 2 {
		t.Fatalf("%d halves, want 2", len(halves))
	}
	files, err := filepath.Glob("../test/parity/*_test.go")
	if err != nil || len(files) == 0 {
		t.Fatalf("no parity tests: %v", err)
	}
	elsewhere := []string{"TestMain", "TestServe", "TestStoreEmptyToken", "TestUnicodeTables", "TestWriteSpec"}
	for _, f := range files {
		src, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		for _, m := range regexp.MustCompile(`(?m)^func (Test\w+)\(`).FindAllStringSubmatch(string(src), -1) {
			n := 0
			for _, h := range halves {
				if h.MatchString(m[1]) {
					n++
				}
			}
			if want := !slices.Contains(elsewhere, m[1]); (n == 1) != want || n > 1 {
				t.Errorf("%s is in %d halves", m[1], n)
			}
		}
	}
}

// Rust's lints are part of make lint, and none of the Rust tools floats.
func TestRustToolsArePinned(t *testing.T) {
	lint := strings.Join(recipes(t)["lint"], "\n")
	for _, want := range []string{"cargo fmt --check", "cargo clippy --locked --all-targets", "-D warnings"} {
		if !strings.Contains(lint, want) {
			t.Errorf("make lint does not run %q:\n%s", want, lint)
		}
	}
	for file, pin := range map[string]string{
		"../Makefile":            `(?m)^CARGO_DENY_VERSION := \d+\.\d+\.\d+\r?$`,
		"../rust-toolchain.toml": `(?m)^channel = "\d+\.\d+\.\d+"\r?$`,
	} {
		b, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		if !regexp.MustCompile(pin).Match(b) {
			t.Errorf("%s has no exact version matching %s", file, pin)
		}
	}
}

// gotool matches a tools/go.mod tool call; group 1 is the tool's name.
const gotool = `(?:\$\(GOTOOL\)|go tool -modfile=tools/go\.mod) (\S+)`

func TestLintToolsComeFromToolsModule(t *testing.T) {
	b, err := os.ReadFile("../tools/go.mod")
	if err != nil {
		t.Fatal(err)
	}
	pinned := map[string]bool{}
	for _, m := range regexp.MustCompile(`(?m)^\t\S+/cmd/([^\s/]+)\r?$`).FindAllStringSubmatch(string(b), -1) {
		pinned[m[1]] = true
	}
	mk := recipes(t)

	t.Run("given the lint and format targets, they never run a dev tool from PATH", func(t *testing.T) {
		viaGotool := regexp.MustCompile(gotool)
		bare := regexp.MustCompile(`(^|[\s;&|]|\$\$\()(golangci-lint|gofumpt|goimports|deadcode|govulncheck|actionlint)(\s|$)`)
		for _, target := range []string{"lint", "lint-workflows", "fmt", "vulncheck"} {
			if len(mk[target]) == 0 {
				t.Errorf("Makefile has no %s target", target)
			}
			for _, line := range mk[target] {
				if bare.MatchString(viaGotool.ReplaceAllString(line, "")) {
					t.Errorf("Makefile %s: %q runs a tool from PATH; use $(GOTOOL) <tool> (tools/go.mod)", target, line)
				}
			}
		}
	})

	t.Run("given a tools/go.mod tool call, the tool is pinned there", func(t *testing.T) {
		for target, lines := range mk {
			for _, line := range lines {
				for _, m := range regexp.MustCompile(gotool).FindAllStringSubmatch(line, -1) {
					if !pinned[m[1]] {
						t.Errorf("Makefile %s runs %s, which tools/go.mod does not pin (go get -tool -modfile=tools/go.mod ...)", target, m[1])
					}
				}
			}
		}
	})
}

// A required status check is matched by job name alone, so two pull-request
// jobs with one name (CI's and Workflows' `lint` once) make the ruleset's
// context ambiguous: whichever reports last decides it.
func TestPullRequestJobNamesAreUnique(t *testing.T) {
	files, err := os.ReadDir("../.github/workflows")
	if err != nil {
		t.Fatal(err)
	}
	seen := map[string]string{}
	for _, f := range files {
		if !strings.HasSuffix(f.Name(), ".yml") {
			continue
		}
		b, err := os.ReadFile("../.github/workflows/" + f.Name())
		if err != nil {
			t.Fatal(err)
		}
		var w struct {
			On   map[string]any `yaml:"on"`
			Jobs map[string]struct {
				Name string `yaml:"name"`
			} `yaml:"jobs"`
		}
		if err := yaml.Unmarshal(b, &w); err != nil {
			t.Fatalf("%s: %v", f.Name(), err)
		}
		if _, ok := w.On["pull_request"]; !ok {
			continue
		}
		for id, j := range w.Jobs {
			name := id
			if j.Name != "" {
				name = j.Name
			}
			if other, ok := seen[name]; ok {
				t.Errorf("job %q runs on pull requests in both %s and %s", name, other, f.Name())
			}
			seen[name] = f.Name()
		}
	}
	if seen["lint"] != "ci.yml" || seen["test"] != "ci.yml" {
		t.Errorf("the required lint and test jobs must come from ci.yml; found %v", seen)
	}
}
