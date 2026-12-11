// Package root assembles the ytrack command tree and runs it.
package root

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"

	"github.com/spf13/pflag"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/api"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/auth"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/doctor"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/feedback"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/project"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/query"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/skill"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/tag"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/upgrade"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/version"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/workitem"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

const longHelp = `An unofficial command-line interface for JetBrains YouTrack.

Environment:
  YTRACK_HOST         YouTrack service URL or host to use instead of the default host
  YTRACK_TOKEN        token to use instead of stored credentials (applies to the active host)
  YTRACK_DEBUG        set to 1 to log HTTP requests to stderr (credentials redacted)
  YTRACK_TIMEOUT      time limit for each HTTP request, e.g. 30s or 2m (default 60s)
  YTRACK_CONFIG_DIR   configuration directory (default ~/.config/ytrack)
  YTRACK_CACHE_DIR    cache directory (default ~/.cache/ytrack)
  YTRACK_BROWSER      command used to open URLs (then the browser config key, BROWSER)
  YTRACK_EDITOR       editor for writing text (then GIT_EDITOR, VISUAL, EDITOR)
  YTRACK_NO_UPDATE_NOTIFIER  set to 1 to turn off the daily release check, its
                      notice and the background upgrade
  YTRACK_NO_AUTO_UPGRADE     set to 1 to turn off only the background upgrade
  GH_TOKEN, GITHUB_TOKEN     GitHub token for upgrade and the release check
                      (else the gh CLI's login); raises GitHub's API rate limit
  NO_COLOR            disable color output (as do --no-color, CLICOLOR=0 and TERM=dumb)
  CLICOLOR_FORCE      set to 1 to color output that is not a terminal (not under NO_COLOR)

Exit codes:
  0 success, 1 failure (including usage errors), 2 cancelled, 4 authentication required`

// NewCmdRoot returns the root command.
func NewCmdRoot(f *cmdutil.Factory) *cobra.Command {
	cmd := &cobra.Command{
		Use:           "ytrack <command> <subcommand> [flags]",
		Short:         "Work with YouTrack from the command line",
		Long:          longHelp,
		Version:       f.AppVersion,
		SilenceErrors: true,
		SilenceUsage:  true,
		// Runnable only to reject an unknown command with suggestions: bare
		// ytrack prints help, as cobra does for a group.
		Args: cmdutil.SubcommandArgs,
		RunE: cmdutil.GroupRunE,
		Example: `  $ ytrack auth login
  $ ytrack issue list -q 'project: APP Assignee: me #Unresolved'
  $ ytrack issue view APP-123 --comments
  $ ytrack work-item add APP-123 --duration 1h30m --text 'Code review'
  $ ytrack api /users/me --fields login,fullName
  $ ytrack api /issues --paginate --fields idReadable,summary --jq '.[].idReadable'`,
	}
	cmd.SetVersionTemplate(`{{printf "ytrack version %s\n" .Version}}`)
	cmd.SetOut(f.IOStreams.Out)
	cmd.SetErr(f.IOStreams.ErrOut)
	cmd.SetIn(f.IOStreams.In)

	pf := cmd.PersistentFlags()
	pf.StringVar(&f.HostFlag, "host", "", "YouTrack `host` or service URL to use")
	pf.BoolVar(&f.Debug, "debug", false, "Log HTTP requests to stderr with credentials redacted")
	pf.Bool("no-color", false, "Disable color output")
	cmd.SetHelpFunc(helpFunc(f.IOStreams))
	// The root runs only to reject unknown commands: no "ytrack <command>"
	// usage line, as in help.
	cmd.SetUsageTemplate(strings.Replace(cmd.UsageTemplate(), "{{if .Runnable}}", "{{if and .Runnable .HasParent}}", 1))

	cmd.SetFlagErrorFunc(cmdutil.FlagError)

	cmd.AddCommand(auth.NewCmdAuth(f))
	cmd.AddCommand(issue.NewCmdIssue(f))
	cmd.AddCommand(workitem.NewCmdWorkItem(f))
	cmd.AddCommand(tag.NewCmdTag(f))
	cmd.AddCommand(project.NewCmdProject(f))
	cmd.AddCommand(query.NewCmdQuery(f))
	cmd.AddCommand(api.NewCmdAPI(f))
	cmd.AddCommand(skill.NewCmdSkill(f))
	cmd.AddCommand(doctor.NewCmdDoctor(f))
	cmd.AddCommand(feedback.NewCmdFeedback(f))
	cmd.AddCommand(version.NewCmdVersion(f))
	cmd.AddCommand(upgrade.NewCmdUpgrade(f, nil))
	helpTopicSuggestions(cmd)
	return cmd
}

// Execute runs the command tree with args, prints any error to stderr and
// returns the exit code. Ctrl-C (SIGINT) or SIGTERM cancels the command's
// context, so requests in flight stop and the command exits 2; a second
// signal ends the process at once, as without ytrack's handling.
func Execute(f *cmdutil.Factory, args []string) clierr.ExitCode {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	go func() {
		<-ctx.Done()
		stop() // restore the default: the next signal kills the process
	}()
	return ExecuteContext(ctx, f, args)
}

// ExecuteContext is Execute under ctx, without signal handling: a command
// that fails after ctx is cancelled reports "cancelled" and exits 2.
func ExecuteContext(ctx context.Context, f *cmdutil.Factory, args []string) clierr.ExitCode {
	if colorOff(args) {
		f.IOStreams.DisableColor()
	}
	cmd := NewCmdRoot(f)
	cmd.SetArgs(args)
	notice := &updateNotice{f: f}
	// Runs once the command and its flags are parsed, so help and usage
	// errors never check, and --json is known.
	cmd.PersistentPreRun = func(c *cobra.Command, _ []string) {
		if !c.HasParent() {
			return // bare ytrack: help only
		}
		refreshSkills(c)
		notice.start(c)
	}
	ran, err := cmd.ExecuteContextC(ctx)
	defer notice.print()
	if err == nil {
		return clierr.ExitOK
	}
	if ctx.Err() != nil && !errors.Is(err, clierr.ErrCancel) {
		err = fmt.Errorf("%w: %w", clierr.ErrCancel, err)
	}
	if u, ok := errors.AsType[*clierr.Usage](err); ok && ran != nil {
		if u.Help == "" {
			u.Help = ran.CommandPath()
		}
		if len(u.Suggest) == 0 && u.Hint == "" {
			u.Hint = numberHint(ran, args)
		}
	}
	printError(f, err)
	return clierr.Code(err)
}

// helpTopicSuggestions keeps cobra's answer to `ytrack help <unknown>`
// (cobra finds it through the root's unknown-command error, which the root's
// own Args replace) and adds the commands it was probably after.
func helpTopicSuggestions(root *cobra.Command) {
	root.InitDefaultHelpCmd()
	hc, _, err := root.Find([]string{"help"})
	if err != nil || hc == root {
		return
	}
	run := hc.Run
	hc.Run = func(c *cobra.Command, args []string) {
		target, rest, err := root.Find(args)
		if err != nil || target != root || len(rest) == 0 {
			run(c, args)
			return
		}
		c.Printf("Unknown help topic %#q\n", args)
		if s := cmdutil.SuggestCommands(root, rest); len(s) > 0 {
			c.Println((&clierr.Usage{Suggest: s}).Guidance())
		}
		cobra.CheckErr(root.Usage())
	}
}

// colorOff reports whether args turn color off: --no-color, or --json, whose
// output is for programs. Checked before parsing so help and errors honour it.
func colorOff(args []string) bool {
	for _, a := range args {
		switch {
		case a == "--":
			return false
		case a == "--no-color", a == "--no-color=true", a == "--json", strings.HasPrefix(a, "--json="):
			return true
		}
	}
	return false
}

func printError(f *cmdutil.Factory, err error) {
	w := f.IOStreams.ErrOut
	cs := f.IOStreams.ErrColorScheme()
	switch {
	case errors.Is(err, clierr.ErrSilent):
		return
	case errors.Is(err, clierr.ErrCancel):
		fmt.Fprintln(w, "cancelled")
		return
	}
	fmt.Fprintln(w, cs.Error("ytrack: "+output.SanitizeText(err.Error())))
	if u, ok := errors.AsType[*clierr.Usage](err); ok && u.Help != "" {
		if g := u.Guidance(); g != "" {
			fmt.Fprintln(w, output.SanitizeText(g))
		}
		fmt.Fprintf(w, "Run '%s' for usage.\n", cs.Bold(u.Help+" --help"))
	}
}

// numberHint explains a number given to a flag that takes no value:
// `--comments 12` (12 became a stray argument) or `--comments=12` (not a
// bool), naming the number flag of the same idea (weak models guess flags; the
// skill bench saw `--comments 12` for `--comments-limit`), or "".
func numberHint(cmd *cobra.Command, args []string) string {
	for i := 0; i < len(args); i++ {
		if args[i] == "--" {
			break // the rest are arguments
		}
		if prev := cmd.Flags().Lookup(strings.TrimPrefix(args[max(i-1, 0)], "--")); i > 0 && prev != nil && prev.Value.Type() != "bool" && !strings.Contains(args[i-1], "=") {
			continue // this word is the previous flag's value
		}
		name, ok := strings.CutPrefix(args[i], "--")
		if !ok {
			continue
		}
		var num string
		if n, v, eq := strings.Cut(name, "="); eq {
			name, num = n, v
		} else if i+1 < len(args) {
			num = args[i+1]
		}
		if !isNumber(num) {
			continue
		}
		fl := cmd.Flags().Lookup(name)
		if fl == nil || fl.Value.Type() != "bool" {
			continue
		}
		if n, ok := fl.Value.(interface{ TakesNumber() bool }); ok && n.TakesNumber() {
			continue // `issue view --comments 12` is valid
		}
		hint := "--" + name + " takes no value"
		cmd.Flags().VisitAll(func(o *pflag.Flag) {
			if strings.HasPrefix(o.Name, name+"-") && o.Value.Type() == "int" {
				hint += "; for a number use --" + o.Name + " " + num
			}
		})
		return hint
	}
	return ""
}

func isNumber(s string) bool {
	_, err := strconv.Atoi(s)
	return err == nil
}
