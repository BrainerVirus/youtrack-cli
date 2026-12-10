package scripts

import (
	"encoding/json"
	"os"
	"regexp"
	"slices"
	"strings"
	"testing"

	"gopkg.in/yaml.v3"
)

// The lint has one definition, the Makefile: CI's jobs and the local
// `workit check` (.workit/checks.json) run the same make targets, and the
// targets take their tools from tools/go.mod. A local pass that CI then fails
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
// checkout and setup-go.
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
		case strings.HasPrefix(s.Uses, "actions/checkout@"), strings.HasPrefix(s.Uses, "actions/setup-go@"):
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
		runs, actions := jobRuns(t, "workflows.yml", "lint")
		if !slices.Equal(runs, []string{"make lint-workflows"}) {
			t.Errorf("workflows.yml lint job runs %q; want only `make lint-workflows`", runs)
		}
		for _, a := range actions {
			if !strings.HasPrefix(a, "zizmorcore/zizmor-action@") {
				t.Errorf("workflows.yml lint job uses %q; only zizmor (not a Go tool) may run outside the Makefile", a)
			}
		}
	})

	t.Run("given .workit/checks.json, its lint checks are the same make targets", func(t *testing.T) {
		for name, want := range map[string][]string{
			"lint":           {"make", "lint"},
			"lint-workflows": {"make", "lint-workflows"},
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
