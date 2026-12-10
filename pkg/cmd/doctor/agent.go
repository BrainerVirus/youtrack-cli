package doctor

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/config"
	"github.com/BrainerVirus/youtrack-cli/internal/skill"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
)

// checkSkill compares the recorded agent skill copies with this ytrack.
// Stale or missing copies in the home directory are repaired with a sync;
// a copy in a repository is the repository's and is only reported.
func checkSkill(version string) Check {
	c := Check{ID: "skill", Status: Pass}
	if !update.IsReleaseBuild(version) {
		c.Summary = "development build: skill copies not compared"
		return c
	}
	reg, err := skill.OpenRegistry()
	if err != nil {
		c.Status, c.Summary, c.Fix = Warn, "cannot read the list of skill copies: "+err.Error(), "ytrack skill list"
		return c
	}
	copies := reg.Copies(version)
	if len(copies) == 0 {
		c.Summary = "no agent skill copies recorded (`ytrack skill install` adds one)"
		return c
	}
	var auto, manual []string
	current := 0
	for _, cp := range copies {
		switch {
		case cp.State == skill.StateCurrent || cp.State == skill.StateNewer:
			current++
		case cp.Managed || cp.State == skill.StateMissing:
			auto = append(auto, fmt.Sprintf("%s (%s)", tilde(cp.Path), strings.TrimSpace(cp.State+" "+cp.Version)))
		default:
			manual = append(manual, tilde(cp.Dir))
		}
	}
	c.Summary = fmt.Sprintf("%d of %d skill copies at %s or newer", current, len(copies), version)
	var fixes []string
	if len(auto) > 0 {
		c.Status = Warn
		c.Summary += "; out of date: " + strings.Join(auto, ", ")
		fixes = append(fixes, "ytrack skill sync")
		c.repair = &repair{what: "refresh the skill copies in your home directory (ytrack skill sync)", do: func() error {
			return syncSkills(version)
		}}
	}
	if len(manual) > 0 {
		c.Status = Warn
		c.Summary += "; repository copies out of date: " + strings.Join(manual, ", ")
		for _, d := range manual {
			fixes = append(fixes, "ytrack skill install --dir "+d)
		}
	}
	c.Fix = strings.Join(fixes, "; ")
	return c
}

// syncSkills is `ytrack skill sync`: it rewrites the managed copies and
// forgets the missing ones.
func syncSkills(version string) error {
	unlock, ok := skill.Lock(10 * time.Second)
	if !ok {
		return errors.New("another ytrack is updating the skill copies; try again")
	}
	defer unlock()
	reg, err := skill.OpenRegistry()
	if err != nil {
		return err
	}
	results, _ := reg.Sync(version)
	var errs []error
	for _, r := range results {
		if r.Action == skill.SyncFailed {
			errs = append(errs, fmt.Errorf("updating %s: %w", tilde(r.Path), r.Err))
		}
	}
	errs = append(errs, reg.Save())
	return errors.Join(errs...)
}

// completionTarget is where a shell's completion script goes.
type completionTarget struct {
	shell string
	// install is where --fix writes it (what install.sh uses).
	install string
	// found lists where it may already be.
	found []string
	// enable says what makes the shell load install, if anything.
	enable string
}

// completionFor returns the target for $SHELL, or false for a shell (or
// OS) this check does not cover.
func completionFor() (completionTarget, bool) {
	if runtime.GOOS == "windows" {
		return completionTarget{}, false
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return completionTarget{}, false
	}
	data := os.Getenv("XDG_DATA_HOME")
	if data == "" {
		data = filepath.Join(home, ".local", "share")
	}
	conf := os.Getenv("XDG_CONFIG_HOME")
	if conf == "" {
		conf = filepath.Join(home, ".config")
	}
	brew := []string{"/opt/homebrew", "/usr/local", "/home/linuxbrew/.linuxbrew"}
	switch filepath.Base(os.Getenv("SHELL")) {
	case "zsh":
		t := completionTarget{
			shell: "zsh", install: filepath.Join(data, "zsh", "site-functions", "_ytrack"),
			enable: "unless " + tilde(filepath.Join(data, "zsh", "site-functions")) + " is in $fpath, add `fpath=(" + tilde(filepath.Join(data, "zsh", "site-functions")) + " $fpath)` before `compinit` in ~/.zshrc",
		}
		t.found = append(t.found, t.install, "/usr/share/zsh/site-functions/_ytrack", "/usr/share/zsh/vendor-completions/_ytrack")
		for _, d := range filepath.SplitList(os.Getenv("FPATH")) {
			t.found = append(t.found, filepath.Join(d, "_ytrack"))
		}
		for _, b := range brew {
			t.found = append(t.found, filepath.Join(b, "share", "zsh", "site-functions", "_ytrack"))
		}
		return t, true
	case "bash":
		t := completionTarget{
			shell: "bash", install: filepath.Join(data, "bash-completion", "completions", "ytrack"),
			enable: "bash-completion (v2) loads it in new shells",
		}
		t.found = append(t.found, t.install, "/usr/share/bash-completion/completions/ytrack", "/etc/bash_completion.d/ytrack")
		for _, b := range brew {
			t.found = append(t.found, filepath.Join(b, "etc", "bash_completion.d", "ytrack"), filepath.Join(b, "share", "bash-completion", "completions", "ytrack"))
		}
		return t, true
	case "fish":
		t := completionTarget{
			shell: "fish", install: filepath.Join(conf, "fish", "completions", "ytrack.fish"),
			enable: "fish loads it in new shells",
		}
		t.found = append(t.found, t.install, "/usr/share/fish/vendor_completions.d/ytrack.fish")
		for _, b := range brew {
			t.found = append(t.found, filepath.Join(b, "share", "fish", "vendor_completions.d", "ytrack.fish"))
		}
		return t, true
	}
	return completionTarget{}, false
}

// checkCompletion looks for the completion script of the login shell.
func checkCompletion(root *cobra.Command) Check {
	c := Check{ID: "completion", Status: Pass}
	t, ok := completionFor()
	if !ok {
		c.Summary = "shell completion not checked for this shell; see `ytrack completion --help`"
		return c
	}
	for _, p := range t.found {
		if fi, err := os.Stat(p); err == nil && !fi.IsDir() {
			c.Summary = t.shell + " completion installed at " + tilde(p)
			return c
		}
	}
	c.Status = Warn
	c.Summary = t.shell + " completion is not installed"
	c.Fix = "ytrack completion " + t.shell + " > " + tilde(t.install) + "; " + t.enable
	c.repair = &repair{what: "install " + t.shell + " completion at " + tilde(t.install), do: func() error {
		var b bytes.Buffer
		var err error
		switch t.shell {
		case "zsh":
			err = root.GenZshCompletion(&b)
		case "bash":
			err = root.GenBashCompletionV2(&b, true)
		case "fish":
			err = root.GenFishCompletion(&b, true)
		}
		if err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Dir(t.install), 0o750); err != nil {
			return err
		}
		return config.WriteFileAtomic(t.install, b.Bytes())
	}}
	return c
}
