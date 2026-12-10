// Package command implements `ytrack issue command`.
package command

import (
	"context"
	"errors"
	"fmt"
	"html"
	"net/http"
	"regexp"
	"slices"
	"strings"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/iostreams"
	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/shared"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// Fields lists the --json fields of issue command.
var Fields = []string{"issue", "url", "issues", "command", "dryRun", "commands", "suggestions"}

type options struct {
	refs    []shared.Ref
	query   string
	comment string
	// issueArgs are the issues as given (IDs or URLs), for a copyable retry.
	issueArgs []string
	silent    bool
	dryRun    bool
	assist    bool
	exporter  *output.Exporter
}

type target struct{ Issue, URL string }

type result struct {
	Issues      []target
	Command     string
	DryRun      bool
	Commands    []adapter.ParsedCommand
	Suggestions []adapter.Suggestion
}

func (r result) ExportData(fields []string) map[string]any {
	issues := make([]map[string]any, len(r.Issues))
	for i, t := range r.Issues {
		issues[i] = map[string]any{"issue": t.Issue, "url": t.URL}
	}
	all := map[string]any{
		"issue": r.Issues[0].Issue, "url": r.Issues[0].URL, "issues": issues,
		"command": r.Command, "dryRun": r.DryRun,
		"commands": shared.ParsedCommands(r.Commands), "suggestions": r.suggestions(),
	}
	out := make(map[string]any, len(fields))
	for _, f := range fields {
		out[f] = all[f]
	}
	return out
}

// suggestions exports the completions with the command each one makes.
func (r result) suggestions() []map[string]any {
	out := make([]map[string]any, len(r.Suggestions))
	for i, s := range r.Suggestions {
		out[i] = map[string]any{"option": s.Option, "description": s.Description, "command": s.Apply(r.Command)}
	}
	return out
}

// NewCmdCommand returns the command command.
func NewCmdCommand(f *cmdutil.Factory) *cobra.Command {
	opts := &options{}
	cmd := &cobra.Command{
		Use:   "command {<id> | <url>}... <command>",
		Short: "Apply a YouTrack command to one or more issues",
		Long: `Apply a YouTrack command, such as "State In Progress for me" or
"Priority Critical tag regression", to one or more issues, as the command
dialog in YouTrack does. The last argument is the command; every argument
before it is an issue, and all of them change in one request. The command
language is YouTrack's own; see
https://www.jetbrains.com/help/youtrack/cloud/commands.html.

YouTrack translates the keywords "for" and "in" into the instance's
language. When it rejects a command with them, ytrack previews it again
with the fields they stand for ("for jdoe" as "Assignee jdoe", "in APP" as
"Project APP"), fewest rewrites first ("for" alone, then "in" alone, then
both), and uses the first one YouTrack understands in every part, with a
note on stderr. A command YouTrack understood is never changed.

--dry-run asks YouTrack how it parses the command for these issues and prints
each part without changing anything; it exits 1 when a part is not
understood. --assist does the same and also prints YouTrack's completions
for the end of the command, each as the full command it makes (marked >),
to find a field name or value. --comment adds a comment along with the change; the comment is
visible to everyone who can see the issue. --silent applies the change
without sending notifications; it needs the Apply Commands Silently
permission in the project.

An issue URL must be on a logged-in host, or named with --host; issue URLs
in one call must share a host.

JSON fields:
  issue     the first issue as given
  url       the first issue's web URL
  issues    [{issue, url}]: every issue, in the order given
  command   the command text
  dryRun    true when nothing was applied
  commands  [{description, error}]: the parts YouTrack parsed; description
            is as YouTrack sent it, which may be HTML
  suggestions  [{option, description, command}]: with --assist, YouTrack's
            completions and the command each makes; [] otherwise`,
		Example: `  $ ytrack issue command APP-123 'State In Progress for me'
  $ ytrack issue command APP-123 'Priority Critical' --dry-run
  $ ytrack issue command APP-123 'State Fi' --assist
  $ ytrack issue command APP-123 'State Fixed' --comment 'Fixed in 2026.3' --silent
  $ ytrack issue command APP-123 APP-124 APP-130 'Assignee me' --dry-run`,
		Args:              cmdutil.MinimumArgs(2, "expected one or more issue IDs or URLs and a command, e.g. APP-123 'State Fixed'"),
		ValidArgsFunction: shared.CompleteIssues(f, -1),
		RunE: func(cmd *cobra.Command, args []string) error {
			ids, query := args[:len(args)-1], args[len(args)-1]
			opts.issueArgs = ids
			var hostRef shared.Ref
			for _, arg := range ids {
				ref, err := shared.ParseRef(arg)
				if err != nil {
					return err
				}
				if ref.ServiceURL != "" {
					if hostRef.ServiceURL != "" && !strings.EqualFold(strings.TrimRight(hostRef.ServiceURL, "/"), strings.TrimRight(ref.ServiceURL, "/")) {
						return clierr.FlagErrorf("issue URLs on different hosts (%s, %s); run one command per host", hostRef.ServiceURL, ref.ServiceURL)
					}
					hostRef = ref
				}
				opts.refs = append(opts.refs, ref)
			}
			opts.query = strings.TrimSpace(query)
			if opts.query == "" {
				return clierr.FlagErrorf("the command is empty")
			}
			if opts.assist {
				opts.dryRun = true
			}
			if opts.dryRun && (opts.silent || cmd.Flags().Changed("comment")) {
				return clierr.FlagErrorf("`--dry-run` and `--assist` apply nothing, so `--comment` and `--silent` do not apply")
			}
			if err := shared.UseRefHostForWrite(f, hostRef); err != nil {
				return err
			}
			return f.WithIssueHostForWrite(cmd.Context(), commonID(opts.refs), func() error { return run(cmd, f, opts) })
		},
	}
	fl := cmd.Flags()
	fl.StringVarP(&opts.comment, "comment", "c", "", "Add a comment `text` with the change")
	fl.BoolVar(&opts.silent, "silent", false, "Apply without sending notifications")
	fl.BoolVarP(&opts.dryRun, "dry-run", "n", false, "Show how YouTrack parses the command without applying it")
	fl.BoolVar(&opts.assist, "assist", false, "Like --dry-run, and also show YouTrack's completions")
	cmdutil.AddJSONFlags(cmd, &opts.exporter, Fields)
	return cmd
}

// commonID returns the first issue ID when every ID has the same project, so
// the host that owns that project can be found; "" otherwise.
func commonID(refs []shared.Ref) string {
	project := cmdutil.IssueProject(refs[0].ID)
	for _, r := range refs[1:] {
		if cmdutil.IssueProject(r.ID) != project {
			return ""
		}
	}
	return refs[0].ID
}

func run(cmd *cobra.Command, f *cmdutil.Factory, opts *options) error {
	ios := f.IOStreams
	ctx := cmd.Context()
	client, host, err := f.APIClient()
	if err != nil {
		return err
	}
	ids := make([]string, len(opts.refs))
	res := result{Command: opts.query, DryRun: opts.dryRun}
	for i, ref := range opts.refs {
		ids[i] = ref.ID
		res.Issues = append(res.Issues, target{Issue: ref.ID, URL: shared.IssueURL(host, ref.ID)})
	}
	idList := strings.Join(ids, ", ")
	c := adapter.Command{Query: opts.query, IssueIDs: ids, Comment: opts.comment, Silent: opts.silent}
	if opts.assist {
		if res.Commands, res.Suggestions, err = adapter.AssistCommand(ctx, client, c); err != nil {
			return shared.NotFound(err, idList, host)
		}
		if alt, _, ok := rewritten(ctx, client, c, res.Commands); ok {
			if cmds, sugg, err := adapter.AssistCommand(ctx, client, alt); err == nil {
				res.Command, res.Commands, res.Suggestions = alt.Query, cmds, sugg
				noteRewrite(ios, "previewing", alt.Query, opts.query)
			}
		}
	} else if opts.dryRun {
		if res.Commands, err = adapter.PreviewCommand(ctx, client, c); err != nil {
			return shared.NotFound(err, idList, host)
		}
		if alt, parts, ok := rewritten(ctx, client, c, res.Commands); ok {
			res.Command, res.Commands = alt.Query, parts
			noteRewrite(ios, "previewing", alt.Query, opts.query)
		}
	} else if res.Commands, err = adapter.ApplyCommand(ctx, client, c); isBadRequest(err) {
		if alt, _, ok := rewritten(ctx, client, c, nil); ok {
			if res.Commands, err = adapter.ApplyCommand(ctx, client, alt); err == nil {
				res.Command = alt.Query
				noteRewrite(ios, "applying", alt.Query, opts.query)
			}
		}
	}
	if err != nil {
		if apiErr, ok := errors.AsType[*transport.APIError](err); ok && opts.silent && apiErr.StatusCode == http.StatusForbidden {
			return silentForbidden(err, f, opts, ids)
		}
		if apiErr, ok := errors.AsType[*transport.APIError](err); ok && apiErr.StatusCode == http.StatusBadRequest {
			return fmt.Errorf("%w\nnothing was changed; `ytrack issue command %s %s --dry-run` shows how YouTrack parses each part (command words follow the instance's language)%s", err, strings.Join(ids, " "), shellQuote(opts.query), fieldHint(ctx, client, ids[0], opts.query))
		}
		return shared.NotFound(err, idList, host)
	}

	switch {
	case opts.exporter != nil:
		if err := opts.exporter.Write(ios, res); err != nil {
			return err
		}
	case opts.dryRun:
		for _, p := range res.Commands {
			prefix := "  "
			if p.Error {
				prefix = "! "
			}
			fmt.Fprintf(ios.Out, "%s%s\n", prefix, output.SanitizeCell(plainText(p.Description)))
		}
		for _, s := range res.Suggestions {
			fmt.Fprintf(ios.Out, "> %s\t%s\n", output.SanitizeCell(s.Apply(res.Command)), output.SanitizeCell(plainText(s.Description)))
		}
	default:
		for _, t := range res.Issues {
			fmt.Fprintf(ios.Out, "%s\t%s\n", t.Issue, t.URL)
		}
		if ios.IsStderrTTY() {
			fmt.Fprintf(ios.ErrOut, "%s Applied %q to %s\n", ios.ErrColorScheme().SuccessIcon(), output.SanitizeCell(res.Command), idList)
		}
	}
	if opts.dryRun {
		if len(res.Commands) == 0 {
			return errors.New("YouTrack did not recognize the command")
		}
		for _, p := range res.Commands {
			if p.Error {
				return errors.New("YouTrack cannot apply part of the command (marked !); nothing was changed" + fieldHint(ctx, client, ids[0], opts.query))
			}
		}
		if opts.exporter == nil && ios.IsStderrTTY() {
			fmt.Fprintf(ios.ErrOut, "Dry run: nothing was applied to %s\n", idList)
		}
	}
	return nil
}

// rewritten returns the command with some of the translated keywords
// "for" and "in" written as the fields they stand for, when YouTrack did
// not understand the command as written (parts has an error, or is nil
// after an apply YouTrack rejected). It previews the candidates of
// shared.CommandRewrites, fewest rewrites first, and returns the first one
// YouTrack understands in every part, with that preview; nothing is
// applied here. YouTrack decides: a command it understood is never
// changed, and an "In" that starts a value ("State In Progress for me")
// stays unless no smaller rewrite works.
func rewritten(ctx context.Context, client *transport.Client, c adapter.Command, parts []adapter.ParsedCommand) (adapter.Command, []adapter.ParsedCommand, bool) {
	failed := func(p adapter.ParsedCommand) bool { return p.Error }
	if parts != nil && !slices.ContainsFunc(parts, failed) {
		return c, nil, false
	}
	for _, q := range shared.CommandRewrites(c.Query) {
		alt := c
		alt.Query = q
		check, err := adapter.PreviewCommand(ctx, client, alt)
		if err != nil {
			return c, nil, false
		}
		if len(check) > 0 && !slices.ContainsFunc(check, failed) {
			return alt, check, true
		}
	}
	return c, nil, false
}

// isBadRequest reports whether err is YouTrack's 400, its answer to a
// command it cannot parse.
func isBadRequest(err error) bool {
	apiErr, ok := errors.AsType[*transport.APIError](err)
	return ok && apiErr.StatusCode == http.StatusBadRequest
}

// noteRewrite says on stderr that the command sent is not the one typed.
func noteRewrite(ios *iostreams.IOStreams, verb, sent, typed string) {
	fmt.Fprintf(ios.ErrOut, "note: %s %q for %q: YouTrack translates the keywords \"for\" and \"in\" into the instance's language, and understands the field names everywhere\n",
		verb, output.SanitizeCell(sent), output.SanitizeCell(typed))
}

// fieldHint is shared.FieldHint on a line of its own, or "".
func fieldHint(ctx context.Context, c *transport.Client, id, query string) string {
	if h := shared.FieldHint(ctx, c, id, query); h != "" {
		return "\n" + h
	}
	return ""
}

// htmlTag matches a real tag only: "<" followed by a letter (start tag) or
// "/" and a letter (end tag), so literal text such as "a < b > c" survives.
var htmlTag = regexp.MustCompile(`</?[A-Za-z][^<>]*>`)

// plainText renders YouTrack's HTML command description, such as
// `Set Assignee <span class="bold">admin</span>`, as plain text: tags dropped,
// then entities decoded (so an escaped "&lt;b&gt;" stays as text). The caller
// sanitizes the result, which removes control characters that entities such
// as "&#27;" decode to. --json keeps the description as YouTrack sent it.
func plainText(s string) string {
	return html.UnescapeString(htmlTag.ReplaceAllString(s, ""))
}

// shellQuote single-quotes s for a copyable command line.
// silentForbidden explains a 403 to --silent: YouTrack applied nothing, and
// the next step is the same command without --silent, or the permission.
func silentForbidden(err error, f *cmdutil.Factory, opts *options, ids []string) error {
	var projects []string
	for _, id := range ids {
		p := cmdutil.IssueProject(id)
		if p == "" {
			projects = nil
			break
		}
		if !slices.Contains(projects, p) {
			projects = append(projects, p)
		}
	}
	where, admin := "in the project", "a project admin"
	if len(projects) > 0 {
		list := strings.Join(projects, ", ")
		where, admin = "in project "+list, "a "+list+" project admin"
		if len(projects) > 1 {
			where, admin = "in projects "+list, "an admin of projects "+list
		}
	}
	retry := []string{"ytrack", "issue", "command"}
	for _, a := range opts.issueArgs {
		retry = append(retry, shared.ShellArg(a))
	}
	retry = append(retry, shared.ShellArg(opts.query))
	if opts.comment != "" {
		retry = append(retry, "--comment", shared.ShellArg(opts.comment))
	}
	if f.HostFlag != "" {
		retry = append(retry, "--host", shared.ShellArg(f.HostFlag))
	}
	return fmt.Errorf("%w\nnothing was changed: --silent needs the Apply Commands Silently permission %s, which this account does not have\n"+
		"to apply it and notify watchers, run: %s\n"+
		"to apply changes silently, ask %s for Apply Commands Silently", err, where, strings.Join(retry, " "), admin)
}

func shellQuote(s string) string {
	return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'"
}
