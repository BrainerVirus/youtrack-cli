// Package doctor implements `ytrack doctor`: deterministic checks of the
// install, configuration, hosts and agent skill, each with its fix.
package doctor

import (
	"os"
	"path/filepath"
	"strings"
)

// Check statuses, and the report's overall status.
const (
	Pass = "pass"
	Warn = "warn"
	Fail = "fail"
)

// Check is one result. ID is stable (per host it ends in @<host>), Fix is
// the exact thing to do when Status is not pass ("" otherwise).
type Check struct {
	ID      string `json:"id"`
	Status  string `json:"status"`
	Summary string `json:"summary"`
	Fix     string `json:"fix"`

	// repair is the safe local repair `doctor --fix` may apply, or nil.
	repair *repair
}

// repair is a local change `doctor --fix` makes after confirmation: it never
// logs in or out and never edits hosts.yml.
type repair struct {
	what string
	do   func() error
}

// Report is every check's result. People are the logins and full names the
// checks saw, for `ytrack feedback` to scrub; they are never printed.
type Report struct {
	Checks  []Check  `json:"checks"`
	Overall string   `json:"overall"`
	People  []string `json:"-"`
}

func (r *Report) add(c Check) {
	if c.Status == Pass {
		c.Fix = ""
	}
	r.Checks = append(r.Checks, c)
}

func (r *Report) finish() {
	r.Overall = Pass
	for _, c := range r.Checks {
		switch c.Status {
		case Fail:
			r.Overall = Fail
			return
		case Warn:
			r.Overall = Warn
		}
	}
}

func (r *Report) repairs() []Check {
	var out []Check
	for _, c := range r.Checks {
		if c.repair != nil && c.Status != Pass {
			out = append(out, c)
		}
	}
	return out
}

func (r *Report) count(status string) int {
	n := 0
	for _, c := range r.Checks {
		if c.Status == status {
			n++
		}
	}
	return n
}

// tilde writes p with the home directory as ~, for shorter, less personal
// summaries.
func tilde(p string) string {
	home, err := os.UserHomeDir()
	if err != nil || home == "" || p == "" {
		return p
	}
	if p == home {
		return "~"
	}
	if rest, ok := strings.CutPrefix(p, home+string(filepath.Separator)); ok {
		return "~" + string(filepath.Separator) + rest
	}
	return p
}
