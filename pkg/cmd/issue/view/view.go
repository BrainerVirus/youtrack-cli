// Package view implements `ytrack issue view`.
package view

import (
	"context"
	"errors"
	"fmt"
	"io"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/cli/go-gh/v2/pkg/text"
	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/iostreams"
	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/shared"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// Fields lists the --json fields of issue view.
var Fields = append(slices.Clone(shared.IssueFields), "comments")

// humanAttrs are the issue attributes the human view shows.
var humanAttrs = []string{
	"idReadable", "summary", "description", "project", "reporter", "created",
	"updated", "resolved", "tags", "customFields", "commentsCount",
}

type options struct {
	ref      shared.Ref
	idArg    int
	web      bool
	comments commentsFlag
	// commentsLimit is how many of the latest comments to show; limitGiven
	// says --comments N or --comments-limit chose it.
	commentsLimit int
	limitGiven    bool
	exporter      *output.Exporter
}

// commentsFlag is --comments: alone it shows the latest --comments-limit
// comments, with a number (--comments=N, or --comments N, see viewArgs) the
// latest N, and 0 none. Its type is bool so it takes no value unless one is
// attached with =.
type commentsFlag struct {
	set bool
	n   int // -1 when no number was given
}

func (c *commentsFlag) String() string {
	if c.n >= 0 {
		return strconv.Itoa(c.n)
	}
	return strconv.FormatBool(c.set)
}

func (c *commentsFlag) Type() string { return "bool" }

// TakesNumber tells the root's usage hints that a number after --comments
// is its value, not a stray argument.
func (c *commentsFlag) TakesNumber() bool { return true }

func (c *commentsFlag) Set(s string) error {
	if b, err := strconv.ParseBool(s); err == nil && !isNumber(s) {
		c.set, c.n = b, -1
		return nil
	}
	n, err := strconv.Atoi(s)
	if err != nil || n < 0 {
		return errors.New("use a number of comments, 0 or more")
	}
	c.set, c.n = true, n
	return nil
}

func isNumber(s string) bool {
	_, err := strconv.Atoi(s)
	return err == nil
}

// viewArgs takes one issue, or with a bare --comments an issue and the
// number of comments, in either order: `--comments 12` leaves 12 as an
// argument because the flag only takes a value attached with =.
func viewArgs(opts *options) cobra.PositionalArgs {
	return func(cmd *cobra.Command, args []string) error {
		opts.idArg = 0
		if len(args) == 2 && cmd.Flags().Changed("comments") && opts.comments.n < 0 {
			for i, a := range args {
				if isNumber(a) && !isNumber(args[1-i]) {
					if err := opts.comments.Set(a); err != nil {
						return clierr.FlagErrorf("invalid --comments %s: %v", a, err)
					}
					opts.idArg = 1 - i
					return nil
				}
			}
		}
		return cmdutil.ExactArgs(1, "expected one issue ID or URL, e.g. APP-123")(cmd, args)
	}
}

// NewCmdView returns the view command.
func NewCmdView(f *cmdutil.Factory) *cobra.Command {
	opts := &options{}
	cmd := &cobra.Command{
		Use:   "view {<id> | <url>}",
		Short: "Show an issue",
		Long: `Show an issue's key fields and description.

The issue is an ID such as APP-123 or its web URL. A URL selects its host.

--comments adds the latest comments (--comments-limit of them, 10 by
default); --comments N shows the latest N, and --comments 0 none. --web opens
the issue in the browser instead. Deleted comments are not shown. To page
through all comments, use ytrack issue comment list <id> --limit N.

JSON fields:
` + shared.IssueFieldsHelp + `
  comments      [{id, text, author, created, updated, url, attachments}]:
                all comments, or the latest --comments-limit when that flag
                or --comments N is given; attachments is [{name, id, size, mimeType}]`,
		Example: `  $ ytrack issue view APP-123
  $ ytrack issue view https://acme.youtrack.cloud/issue/APP-123 --comments
  $ ytrack issue view APP-123 --comments 20
  $ ytrack issue view APP-123 --json summary,state,comments --jq '.comments | length'`,
		Args:              viewArgs(opts),
		ValidArgsFunction: shared.CompleteIssues(f, 1),
		RunE: func(cmd *cobra.Command, args []string) error {
			ref, err := shared.ParseRef(args[opts.idArg])
			if err != nil {
				return err
			}
			opts.ref = ref
			opts.limitGiven = cmd.Flags().Changed("comments-limit")
			if opts.commentsLimit < 1 {
				return clierr.FlagErrorf("invalid --comments-limit %d: use a positive number", opts.commentsLimit)
			}
			if opts.comments.n >= 0 {
				if opts.limitGiven {
					return clierr.FlagErrorf("use either --comments N or --comments-limit, not both")
				}
				opts.commentsLimit, opts.limitGiven = opts.comments.n, true
			}
			if err := cmdutil.MutuallyExclusive("cannot use `--web` with `--json` or `--comments`", opts.web, opts.exporter != nil || cmd.Flags().Changed("comments")); err != nil {
				return err
			}
			if err := shared.UseRefHost(f, ref, !opts.web); err != nil {
				return err
			}
			if opts.web {
				return openWeb(f, ref.ID)
			}
			return f.WithIssueHost(cmd.Context(), ref.ID, func() error { return run(cmd, f, opts) })
		},
	}
	fl := cmd.Flags()
	fl.BoolVarP(&opts.web, "web", "w", false, "Open the issue in the browser")
	opts.comments.n = -1
	fl.VarPF(&opts.comments, "comments", "c", "Show the latest comments; --comments N shows the latest N (0 for none)").NoOptDefVal = "true"
	fl.IntVar(&opts.commentsLimit, "comments-limit", 10, "Number of latest comments --comments shows")
	cmdutil.AddJSONFlags(cmd, &opts.exporter, Fields)
	cmdutil.GuessFlag(cmd, "limit", "--comments N", "ytrack issue comment list <id> --limit N")
	return cmd
}

func openWeb(f *cmdutil.Factory, id string) error {
	cfg, err := f.Config()
	if err != nil {
		return err
	}
	host, err := f.ResolveHost(cfg)
	if err != nil {
		return err
	}
	u := shared.IssueURL(host, id)
	if f.IOStreams.IsStderrTTY() {
		fmt.Fprintf(f.IOStreams.ErrOut, "Opening %s in your browser.\n", u)
	}
	return f.Browser.Browse(u)
}

func run(cmd *cobra.Command, f *cmdutil.Factory, opts *options) error {
	client, host, err := f.APIClient()
	if err != nil {
		return err
	}
	ctx := cmd.Context()
	id := opts.ref.ID

	if opts.exporter != nil {
		wantComments := slices.Contains(opts.exporter.Fields, "comments")
		var extra []string
		if wantComments {
			extra = []string{"idReadable"} // comment URLs need it
		}
		if wantComments && opts.limitGiven && opts.commentsLimit > 0 {
			extra = append(extra, "commentsCount")
		}
		issue, err := adapter.GetIssue(ctx, client, id, shared.Attrs(opts.exporter.Fields, extra...))
		if err != nil {
			return shared.NotFound(err, id, host)
		}
		out := shared.Issue{Issue: issue, Host: host}
		if wantComments && !(opts.limitGiven && opts.commentsLimit == 0) {
			skip, limit := 0, 0
			if opts.limitGiven {
				skip, limit = max(0, issue.CommentsCount-opts.commentsLimit), opts.commentsLimit
			}
			if out.Comments, err = adapter.ListComments(ctx, client, id, skip, limit); err != nil {
				return err
			}
			if out.CommentFiles, err = commentFiles(ctx, client, id); err != nil {
				return err
			}
		}
		return opts.exporter.Write(f.IOStreams, out)
	}

	issue, err := adapter.GetIssue(ctx, client, id, humanAttrs)
	if err != nil {
		return shared.NotFound(err, id, host)
	}
	show := opts.comments.set && opts.commentsLimit > 0
	var comments []adapter.Comment
	if show && issue.CommentsCount > 0 {
		skip := max(0, issue.CommentsCount-opts.commentsLimit)
		if comments, err = adapter.ListComments(ctx, client, id, skip, opts.commentsLimit); err != nil {
			return err
		}
	}
	p := printer{w: f.IOStreams.Out, tty: f.IOStreams.IsStdoutTTY(), cs: f.IOStreams.ColorScheme(), now: f.Clock()}
	p.issue(shared.Issue{Issue: issue, Host: host}, show, comments)
	return nil
}

// commentFiles returns the issue's comment attachments by comment ID, from
// one listing of all its attachments.
func commentFiles(ctx context.Context, client *transport.Client, id string) (map[string][]adapter.Attachment, error) {
	all, err := adapter.ListAttachments(ctx, client, id)
	if err != nil {
		return nil, err
	}
	out := map[string][]adapter.Attachment{}
	for _, a := range all {
		if a.CommentID != "" {
			out[a.CommentID] = append(out[a.CommentID], a.Attachment)
		}
	}
	return out, nil
}

type printer struct {
	w   io.Writer
	tty bool
	cs  *iostreams.ColorScheme
	now time.Time
}

func (p printer) time(t time.Time) string {
	if t.IsZero() {
		return ""
	}
	if p.tty {
		return text.RelativeTimeAgo(p.now, t)
	}
	return t.UTC().Format(time.RFC3339)
}

// kv prints one "Key: value" line; both are sanitized onto one line.
func (p printer) kv(key, value string) {
	p.styledKV(key, value, nil)
}

// styledKV prints "Key:" padded and dim, then the value, styled when style
// is set. Both are sanitized before styling.
func (p printer) styledKV(key, value string, style func(string) string) {
	if value == "" {
		return
	}
	label := output.SanitizeCell(key) + ":"
	pad := strings.Repeat(" ", max(0, 11-len([]rune(label))))
	v := output.SanitizeCell(value)
	if style != nil {
		v = style(v)
	}
	fmt.Fprintf(p.w, "%s%s %s\n", p.cs.Dim(label), pad, v)
}

func userString(u *adapter.User) string {
	if u == nil {
		return ""
	}
	if u.FullName == "" || u.FullName == u.Login {
		return u.Login
	}
	return u.FullName + " (" + u.Login + ")"
}

func (p printer) issue(is shared.Issue, showComments bool, comments []adapter.Comment) {
	fmt.Fprintf(p.w, "%s: %s\n", p.cs.Accent(output.SanitizeCell(is.IDReadable)), p.cs.Bold(output.SanitizeCell(is.Summary)))
	if is.Project != nil {
		project := is.Project.ShortName
		if is.Project.Name != "" && is.Project.Name != project {
			project += " (" + is.Project.Name + ")"
		}
		p.kv("Project", project)
	}
	p.kv("Reporter", userString(is.Reporter))
	p.kv("Created", p.time(is.Created))
	p.kv("Updated", p.time(is.Updated))
	if is.Resolved != nil {
		p.kv("Resolved", p.time(*is.Resolved))
	}
	p.kv("Tags", strings.Join(is.Tags, ", "))
	for _, cf := range is.CustomFields {
		value := cf.String()
		var style func(string) string
		switch cf.Name {
		case adapter.AssigneeField:
			value = userString(is.Assignee())
		case "State":
			resolved := is.Resolved != nil
			style = func(s string) string { return p.cs.State(s, resolved) }
		case "Priority":
			style = p.cs.Priority
		}
		p.styledKV(cf.Name, value, style)
	}

	fmt.Fprintln(p.w)
	desc := strings.TrimSpace(output.SanitizeText(is.Description))
	if desc == "" {
		desc = "No description provided."
	}
	fmt.Fprintln(p.w, desc)
	fmt.Fprintln(p.w)

	switch {
	case showComments && len(comments) > 0:
		fmt.Fprintln(p.w, p.cs.Bold(fmt.Sprintf("Comments (latest %d of %d):", len(comments), is.CommentsCount)))
		for _, c := range comments {
			fmt.Fprintf(p.w, "\n%s • %s\n", p.cs.Bold(output.SanitizeCell(userString(c.Author))), p.cs.Dim(p.time(c.Created)))
			fmt.Fprintln(p.w, text.Indent(strings.TrimSpace(output.SanitizeText(c.Text)), "  "))
		}
		fmt.Fprintln(p.w)
	case showComments:
		fmt.Fprintln(p.w, "No comments.")
	case is.CommentsCount > 0:
		fmt.Fprintf(p.w, "%s; use --comments to view them.\n", text.Pluralize(is.CommentsCount, "comment"))
	}
	fmt.Fprintf(p.w, "%s %s\n", p.cs.Dim("View this issue on YouTrack:"), shared.IssueURL(is.Host, is.IDReadable))
}
