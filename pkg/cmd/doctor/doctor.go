package doctor

import (
	"context"
	"encoding/json"
	"fmt"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/config"
	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// Options select what Run checks.
type Options struct {
	// AllHosts also checks hosts that `auth paths` tie to other folders.
	AllHosts bool
}

// Run makes every check and returns the report; it changes nothing.
func Run(ctx context.Context, f *cmdutil.Factory, root *cobra.Command, opts Options) *Report {
	r := &Report{}
	r.add(checkBinary(f))
	cfg, cfgErr := f.Config()
	statePath, _ := update.StatePath()
	r.add(checkVersion(f, cfg, statePath))
	r.add(checkUpgrade(f, cfg, statePath))

	if dir, err := config.Dir(); err == nil {
		r.add(checkDir("files.config", "config folder", dir, []string{"hosts.yml", "config.yml"}, []string{"credentials.yml"}))
	}
	if dir, err := config.StateDir(); err == nil {
		r.add(checkDir("files.state", "state folder", dir, nil, nil))
	}
	if dir, err := config.CacheDir(); err == nil {
		r.add(checkDir("files.cache", "cache folder", dir, nil, nil))
	}
	if cfgErr != nil {
		r.add(Check{
			ID: "files.config.read", Status: Fail, Summary: "cannot read the configuration: " + cfgErr.Error(),
			Fix: "fix or move the file the error names; `ytrack auth login` writes hosts.yml again",
		})
	} else {
		hostChecks(ctx, f, cfg, opts.AllHosts, r)
	}
	r.add(checkSkill(f.AppVersion))
	if root != nil {
		r.add(checkCompletion(root))
	}
	r.finish()
	return r
}

// NewCmdDoctor returns the doctor command.
func NewCmdDoctor(f *cmdutil.Factory) *cobra.Command {
	var jsonOut, fix, yes, allHosts bool
	cmd := &cobra.Command{
		Use:   "doctor",
		Short: "Check the install, configuration, hosts and agent skill",
		Long: `Check that ytrack works here, and print each problem with the exact fix.

It checks which ytrack runs (its version, build and other copies on PATH),
the cached latest release, the background upgrade and its settings, that
the config, state and cache folders are readable and writable (and on Unix,
that other users cannot read the config files), the logged-in hosts, the
default host, the host this folder uses and why, the OS keyring, the agent
skill copies and shell completion.

For each logged-in host meant for this folder (or the one --host names) it
checks, at the same time, where the token comes from, that the host
answers, that it accepts the token, its YouTrack version, the account's UI
language (a non-English one translates search and command keywords) and
the clock difference. Each request gets YTRACK_TIMEOUT (default here 5s) per
attempt and time for its retries, so a slow host's later checks are never
cut short by its earlier ones. A host whose "ytrack auth paths" tie it to
other folders is neither contacted nor named, unless you pass --all-hosts.

--fix applies only safe local repairs after you confirm (--yes without a
terminal): it refreshes skill copies, installs shell completion and
restricts file permissions. It never logs in or out and never edits
hosts.yml.

JSON (--json): {"checks": [{"id", "status", "summary", "fix"}], "overall"}.
status and overall are pass, warn or fail; fix is "" for a pass. Host
checks have ids such as auth@<host>.

Exit status: 0 when no check fails (warnings included), 1 when one fails.`,
		Example: `  $ ytrack doctor
  $ ytrack doctor --json
  $ ytrack doctor --host acme.youtrack.cloud
  $ ytrack doctor --fix`,
		Args: cmdutil.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if yes && !fix {
				return clierr.FlagErrorf("--yes applies only with --fix")
			}
			root := cmd.Root()
			r := Run(cmd.Context(), f, root, Options{AllHosts: allHosts})
			if fix {
				applied, err := applyRepairs(f, r, yes)
				if err != nil {
					return err
				}
				if applied {
					r = Run(cmd.Context(), f, root, Options{AllHosts: allHosts})
				}
			}
			if jsonOut {
				enc := json.NewEncoder(f.IOStreams.Out)
				enc.SetIndent("", "  ")
				enc.SetEscapeHTML(false)
				if err := enc.Encode(r); err != nil {
					return err
				}
			} else {
				render(f, r, fix)
			}
			if r.Overall == Fail {
				return clierr.ErrSilent
			}
			return nil
		},
	}
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print the checks as JSON")
	cmd.Flags().BoolVar(&fix, "fix", false, "Apply safe local repairs after confirmation")
	cmd.Flags().BoolVar(&yes, "yes", false, "Apply the --fix repairs without asking")
	cmd.Flags().BoolVar(&allHosts, "all-hosts", false, "Also check hosts tied to other folders by auth paths")
	return cmd
}

// applyRepairs lists the repairs, asks (unless yes) and applies them. It
// reports whether it changed anything.
func applyRepairs(f *cmdutil.Factory, r *Report, yes bool) (bool, error) {
	w := f.IOStreams.ErrOut
	todo := r.repairs()
	if len(todo) == 0 {
		fmt.Fprintln(w, "Nothing to repair.")
		return false, nil
	}
	fmt.Fprintln(w, "Repairs:")
	for _, c := range todo {
		fmt.Fprintf(w, "  - %s\n", output.SanitizeText(c.repair.what))
	}
	if !yes {
		if !f.IOStreams.CanPrompt() {
			return false, clierr.FlagErrorf("--fix needs confirmation; pass --yes to apply the repairs above")
		}
		ok, err := f.Prompter.Confirm(fmt.Sprintf("Apply %d repair(s)?", len(todo)))
		if err != nil {
			return false, err
		}
		if !ok {
			return false, clierr.ErrCancel
		}
	}
	okSym, failSym := f.IOStreams.Symbols()
	for _, c := range todo {
		if err := c.repair.do(); err != nil {
			fmt.Fprintf(w, "%s %s: %s\n", failSym, output.SanitizeText(c.repair.what), output.SanitizeText(err.Error()))
			continue
		}
		fmt.Fprintf(w, "%s %s\n", okSym, output.SanitizeText(c.repair.what))
	}
	return true, nil
}

func render(f *cmdutil.Factory, r *Report, fixed bool) {
	w := f.IOStreams.Out
	cs := f.IOStreams.ColorScheme()
	okSym, failSym := f.IOStreams.Symbols()
	warnSym := cs.Yellow("!")
	for _, c := range r.Checks {
		sym := okSym
		switch c.Status {
		case Warn:
			sym = warnSym
		case Fail:
			sym = failSym
		}
		fmt.Fprintf(w, "%s %s\n", sym, output.SanitizeText(c.Summary))
		if c.Fix != "" {
			fmt.Fprintf(w, "  fix: %s\n", cs.Bold(output.SanitizeText(c.Fix)))
		}
	}
	warns, fails := r.count(Warn), r.count(Fail)
	fmt.Fprintf(w, "\n%d checks: %d passed, %d warning(s), %d failed\n", len(r.Checks), len(r.Checks)-warns-fails, warns, fails)
	if n := len(r.repairs()); n > 0 && !fixed {
		fmt.Fprintf(w, "`ytrack doctor --fix` can repair %d of them.\n", n)
	}
}
