// Package feedback implements `ytrack feedback`: a scrubbed GitHub issue
// for ytrack itself, shown in full and sent only after confirmation.
package feedback

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/url"
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"runtime"
	"slices"
	"strings"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/config"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/doctor"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// Repo is the repository issues go to.
const Repo = "BrainerVirus/youtrack-cli"

// AdvisoryURL is where security problems are reported, privately.
const AdvisoryURL = "https://github.com/" + Repo + "/security/advisories/new"

// maxURL is the longest prefilled issue URL opened in a browser; GitHub
// and browsers refuse much longer ones.
const maxURL = 8000

// Test seams.
var (
	hostname = os.Hostname
	username = func() string {
		if u, err := user.Current(); err == nil {
			name := u.Username
			if i := strings.LastIndexAny(name, `\/`); i >= 0 {
				name = name[i+1:]
			}
			return name
		}
		return os.Getenv("USER")
	}
)

// kinds maps --kind to the title prefix and label (from the repository's
// issue forms).
var kinds = map[string]struct{ prefix, label, happened, expected string }{
	"bug":      {"bug: ", "bug", "What happened", "What I expected"},
	"idea":     {"feat: ", "enhancement", "Idea", "Why"},
	"question": {"question: ", "", "Question", "Context"},
}

type options struct {
	title, kind, expected, actual, command string
	yes, dryRun                            bool
	// draft is what the user typed at the questions.
	draft *cmdutil.Draft
}

// NewCmdFeedback returns the feedback command.
func NewCmdFeedback(f *cmdutil.Factory) *cobra.Command {
	o := &options{}
	cmd := &cobra.Command{
		Use:   "feedback",
		Short: "Report a ytrack bug, question or idea on GitHub",
		Long: `Write a GitHub issue for ytrack itself: a title, the kind (bug, question
or idea), what happened and what you expected, the ytrack version, OS and
architecture, the failing command and the "ytrack doctor --json" report.

Work data stays private: before anything is shown, the issue is scrubbed of
your home folder (~), user name and machine name, every YouTrack host
(<host-N>), logins, e-mail addresses and full names (<user>), git remotes,
URLs with a user, IP addresses, the current folder's and its project
folders' names and paths holding them (<path>), issue IDs and project short
names in any case (<PROJ-N>, <PROJ>), tokens, the values of keys such as
my_token= and secret-like strings, names of other servers (<host>), and
query strings. The command keeps only its command and flag names, JSON
field lists and numbers; other arguments become <arg> or <value>.

Scrubbing cannot recognize what ytrack does not know: names of other
people and of saved searches in what you write stay as they are. Read the
issue before you send it.

ytrack prints the exact issue and asks before sending it (without a
terminal, --yes sends it; --dry-run only prints it). With the GitHub CLI
logged in, it runs "gh issue create -R BrainerVirus/youtrack-cli";
otherwise it opens a prefilled new-issue page, and when that URL is too
long it saves the body to a file and prints the URL and the file's path.

Never report a security problem here: --kind security prints where to
report it privately and sends nothing.`,
		Example: `  $ ytrack feedback --title 'issue view crashes' --actual 'panic: nil map' --expected 'the issue' --command 'ytrack issue view APP-1 --comments'
  $ ytrack feedback --kind idea --title 'a --since flag for issue list' --dry-run`,
		Args: cmdutil.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			err := run(cmd, f, o)
			o.draft.Settle(err)
			return err
		},
	}
	fl := cmd.Flags()
	fl.StringVar(&o.title, "title", "", "Issue `title`")
	fl.StringVar(&o.kind, "kind", "bug", "Kind of feedback: bug, question or idea (security: how to report privately)")
	fl.StringVar(&o.actual, "actual", "", "What happened (for a question or idea: the question or idea)")
	fl.StringVar(&o.expected, "expected", "", "What you expected (for a question or idea: the context)")
	fl.StringVar(&o.command, "command", "", "The failing ytrack `command line`; its arguments are scrubbed")
	fl.BoolVar(&o.yes, "yes", false, "Send without asking")
	fl.BoolVar(&o.dryRun, "dry-run", false, "Only print the scrubbed issue")
	return cmd
}

func run(cmd *cobra.Command, f *cmdutil.Factory, o *options) error {
	ios := f.IOStreams
	if o.kind == "security" {
		fmt.Fprintf(ios.ErrOut, "Report security problems privately: %s (see SECURITY.md).\n", AdvisoryURL)
		return fmt.Errorf("ytrack feedback does not send security reports; use %s", AdvisoryURL)
	}
	kind, ok := kinds[o.kind]
	if !ok {
		return clierr.FlagErrorf("invalid --kind %q: use bug, question, idea or security", o.kind)
	}
	if err := ask(f, o); err != nil {
		return err
	}
	report := doctor.Run(cmd.Context(), f, cmd.Root(), doctor.Options{})
	sc := scrubber(f, report)
	title, body, err := compose(cmd.Root(), f, o, kind.happened, kind.expected, report)
	if err != nil {
		return err
	}
	title = sc.Scrub(title)
	if !strings.HasPrefix(strings.ToLower(title), kind.prefix) {
		title = kind.prefix + title
	}
	body = sc.Scrub(body)

	fmt.Fprintf(ios.Out, "Repository: %s\nTitle: %s\n", Repo, title)
	if kind.label != "" {
		fmt.Fprintf(ios.Out, "Labels: %s\n", kind.label)
	}
	fmt.Fprintf(ios.Out, "\n%s", body)
	fmt.Fprintln(ios.ErrOut, "\nRead the issue above: scrubbing cannot recognize people or saved searches it does not know.")
	if o.dryRun {
		return nil
	}
	if !o.yes {
		if !ios.CanPrompt() {
			return clierr.FlagErrorf("sending needs confirmation; pass --yes to send the issue above, or --dry-run")
		}
		ok, err := f.Prompter.Confirm("Send this issue to github.com/" + Repo + "?")
		if err != nil {
			return err
		}
		if !ok {
			return clierr.ErrCancel
		}
	}
	return send(cmd.Context(), f, title, body, kind.label)
}

// ask prompts for what the flags left out, on a terminal; without one only
// --title is required.
func ask(f *cmdutil.Factory, o *options) error {
	if !f.IOStreams.CanPrompt() {
		if strings.TrimSpace(o.title) == "" {
			return clierr.FlagErrorf("--title required when not running interactively")
		}
		return nil
	}
	for _, q := range []struct {
		v      *string
		prompt string
	}{
		{&o.title, "Title:"},
		{&o.actual, "What happened?"},
		{&o.expected, "What did you expect?"},
		{&o.command, "The failing ytrack command (empty for none):"},
	} {
		if *q.v != "" {
			continue
		}
		v, err := f.Prompter.Input(q.prompt, "")
		if err != nil {
			return err
		}
		*q.v = v
		if v == "" {
			continue
		}
		if text := q.prompt + " " + v + "\n"; o.draft == nil {
			o.draft = cmdutil.WriteDraft(f, "the feedback was not sent", "ytrack-feedback-", text)
		} else {
			o.draft.Add(text)
		}
	}
	if strings.TrimSpace(o.title) == "" {
		return clierr.FlagErrorf("a title is required")
	}
	return nil
}

// scrubber knows the private names of this machine and configuration.
func scrubber(f *cmdutil.Factory, r *doctor.Report) Scrubber {
	sc := Scrubber{People: slices.Clone(r.People)}
	sc.Home, _ = os.UserHomeDir()
	if h, err := hostname(); err == nil {
		sc.Machine = h
	}
	if u := username(); u != "" {
		sc.People = append(sc.People, u)
	}
	if cfg, err := f.Config(); err == nil {
		for _, k := range cfg.HostKeys() {
			e := cfg.Host(k)
			sc.Hosts = append(sc.Hosts, e.URL, k)
			if e.User != "" {
				sc.People = append(sc.People, e.User)
			}
		}
	}
	if h := os.Getenv("YTRACK_HOST"); h != "" {
		sc.Hosts = append(sc.Hosts, h)
	}
	if dir, err := config.CacheDir(); err == nil {
		sc.Projects = config.ProjectCache{Dir: dir}.Projects()
	}
	getwd := f.WorkDir
	if getwd == nil {
		getwd = os.Getwd
	}
	if wd, err := getwd(); err == nil && wd != "" {
		sc.Dirs = append(sc.Dirs, projectDirs(sc.Home, wd)...)
		if r, err := filepath.EvalSymlinks(wd); err == nil && r != wd {
			for _, d := range projectDirs(sc.Home, r) {
				if !slices.Contains(sc.Dirs, d) {
					sc.Dirs = append(sc.Dirs, d)
				}
			}
		}
	}
	return sc
}

// projectDirs returns the name of the folder wd and, when wd is under
// home, of each project-like folder between them (~/work/acme-group/ri:
// ri and acme-group, not work).
func projectDirs(home, wd string) []string {
	out := []string{filepath.Base(wd)}
	rel, err := filepath.Rel(home, wd)
	if home == "" || err != nil || rel == "." || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		return out
	}
	parts := strings.Split(rel, string(filepath.Separator))
	for _, p := range parts[:len(parts)-1] {
		if projectLike(p) && !slices.Contains(out, p) {
			out = append(out, p)
		}
	}
	return out
}

// compose writes the title and the Markdown body, before scrubbing.
func compose(root *cobra.Command, f *cmdutil.Factory, o *options, happened, expected string, r *doctor.Report) (title, body string, err error) {
	var b strings.Builder
	section := func(head, text string) {
		if strings.TrimSpace(text) != "" {
			fmt.Fprintf(&b, "### %s\n\n%s\n\n", head, strings.TrimSpace(text))
		}
	}
	section(happened, o.actual)
	section(expected, o.expected)
	if strings.TrimSpace(o.command) != "" {
		fmt.Fprintf(&b, "### Command\n\n```sh\n%s\n```\n\n", scrubCommand(root, o.command))
	}
	build := "release"
	if !update.IsRelease(f.AppVersion) {
		build = "development build"
	}
	fmt.Fprintf(&b, "### Environment\n\nytrack %s (%s), %s/%s\n\n", f.AppVersion, build, runtime.GOOS, runtime.GOARCH)
	var doc bytes.Buffer
	enc := json.NewEncoder(&doc)
	enc.SetIndent("", "  ")
	enc.SetEscapeHTML(false)
	if err := enc.Encode(r); err != nil {
		return "", "", err
	}
	fmt.Fprintf(&b, "<details><summary>ytrack doctor --json</summary>\n\n```json\n%s```\n\n</details>\n\n", doc.String())
	b.WriteString("Sent with `ytrack feedback`; hosts, people, projects, issue IDs, paths and tokens are replaced by placeholders.\n")
	return strings.TrimSpace(o.title), b.String(), nil
}

// send creates the issue with the GitHub CLI when it is logged in, else
// opens a prefilled new-issue page (or, when that URL is too long, saves
// the body to a file and opens a page with the title only).
func send(ctx context.Context, f *cmdutil.Factory, title, body, label string) error {
	ios := f.IOStreams
	if gh, err := exec.LookPath("gh"); err == nil && exec.CommandContext(ctx, gh, "auth", "status", "--hostname", "github.com").Run() == nil { //nolint:gosec // gh is the user's GitHub CLI
		args := []string{"issue", "create", "-R", Repo, "--title", title, "--body-file", "-"}
		if label != "" {
			args = append(args, "--label", label)
		}
		c := exec.CommandContext(ctx, gh, args...) //nolint:gosec // gh is the user's GitHub CLI; the body goes on stdin
		c.Stdin = strings.NewReader(body)
		var out, errOut bytes.Buffer
		c.Stdout, c.Stderr = &out, &errOut
		if err := c.Run(); err != nil {
			return fmt.Errorf("gh issue create failed: %w: %s", err, strings.TrimSpace(errOut.String()))
		}
		fmt.Fprintf(ios.ErrOut, "Created %s\n", strings.TrimSpace(out.String()))
		return nil
	}
	q := url.Values{"title": {title}, "body": {body}}
	if label != "" {
		q.Set("labels", label)
	}
	link := "https://github.com/" + Repo + "/issues/new?" + q.Encode()
	if len(link) > maxURL {
		file, err := os.CreateTemp("", "ytrack-feedback-*.md")
		if err != nil {
			return err
		}
		if _, err := file.WriteString(body); err != nil {
			_ = file.Close()
			return err
		}
		if err := file.Close(); err != nil {
			return err
		}
		q.Del("body")
		link = "https://github.com/" + Repo + "/issues/new?" + q.Encode()
		fmt.Fprintf(ios.ErrOut, "The issue is too long for a link; paste the body from %s\n", file.Name())
	}
	fmt.Fprintf(ios.ErrOut, "Open %s to send it.\n", link)
	if err := f.Browser.Browse(link); err != nil {
		fmt.Fprintf(ios.ErrOut, "could not open a browser: %s\n", err)
	}
	return nil
}
