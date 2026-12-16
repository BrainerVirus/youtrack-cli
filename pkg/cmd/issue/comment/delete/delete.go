// Package delete implements `ytrack issue comment delete`.
package delete

import (
	"fmt"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/comment/deletion"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/shared"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

type options struct {
	ref       shared.Ref
	commentID string
	yes       bool
	permanent bool
	exporter  *output.Exporter
}

// NewCmdDelete returns the comment delete command.
func NewCmdDelete(f *cmdutil.Factory) *cobra.Command {
	opts := &options{}
	cmd := &cobra.Command{
		Use:   "delete {<id> | <url>} <comment-id>",
		Short: "Delete a comment",
		Long: `Delete a comment from an issue. Find comment IDs with "ytrack issue
comment list".

Like Delete in the YouTrack web UI, it hides the comment from the issue,
and "ytrack issue comment restore" brings it back. This needs the Delete
Comment permission for your own comments and Delete Not Own Comment for
other people's.

--permanent removes the comment and the files attached to it from
YouTrack instead. It cannot be undone, and YouTrack allows it only to
users with the right to delete comments permanently.

In a terminal it shows the comment and asks before deleting it; otherwise
--yes is required.

` + deletion.FieldsHelp,
		Example: `  $ ytrack issue comment delete APP-123 4-17
  $ ytrack issue comment delete APP-123 4-17 --yes
  $ ytrack issue comment delete APP-123 4-17 --permanent --yes`,
		Args:              cmdutil.ExactArgs(2, "expected an issue ID or URL and a comment ID, e.g. APP-123 4-17"),
		ValidArgsFunction: shared.CompleteIssues(f, 1),
		RunE: func(cmd *cobra.Command, args []string) error {
			ref, err := shared.ParseRef(args[0])
			if err != nil {
				return err
			}
			opts.ref = ref
			if opts.commentID, err = shared.ParseCommentID(args[1]); err != nil {
				return err
			}
			if !opts.yes && !f.IOStreams.CanPrompt() {
				return clierr.FlagErrorf("`--yes` is required to delete a comment when not running interactively")
			}
			if err := shared.UseRefHost(f, ref, true); err != nil {
				return err
			}
			return f.WithIssueHostForWrite(cmd.Context(), ref.ID, func() error { return run(cmd, f, opts) })
		},
	}
	cmd.Flags().BoolVarP(&opts.yes, "yes", "y", false, "Delete without asking for confirmation")
	cmd.Flags().BoolVar(&opts.permanent, "permanent", false, "Remove the comment for good instead of hiding it (cannot be undone)")
	cmdutil.AddJSONFlags(cmd, &opts.exporter, deletion.Fields)
	return cmd
}

func run(cmd *cobra.Command, f *cmdutil.Factory, opts *options) error {
	client, host, err := f.APIClient()
	if err != nil {
		return err
	}
	ctx := cmd.Context()
	if !opts.yes {
		c, err := adapter.GetComment(ctx, client, opts.ref.ID, opts.commentID)
		if err != nil {
			return shared.CommentNotFound(err, opts.ref.ID, opts.commentID, host)
		}
		author := ""
		if c.Author != nil {
			author = " by " + c.Author.Login
		}
		question := fmt.Sprintf("Delete comment %s on %s%s, %q? It can be restored.", c.ID, opts.ref.ID, author, shared.Excerpt(c.Text))
		if opts.permanent {
			question = fmt.Sprintf("Permanently delete comment %s on %s%s, %q, with its files? This cannot be undone.", c.ID, opts.ref.ID, author, shared.Excerpt(c.Text))
		}
		ok, err := f.Prompter.Confirm(question)
		if err != nil {
			return err
		}
		if !ok {
			return clierr.ErrCancel
		}
	}
	issueID := opts.ref.ID
	if opts.permanent {
		if err := adapter.DeleteComment(ctx, client, opts.ref.ID, opts.commentID); err != nil {
			return deletion.Error(err, opts.ref.ID, opts.commentID, host, deletion.Remove)
		}
	} else {
		c, err := adapter.SoftDeleteComment(ctx, client, opts.ref.ID, opts.commentID)
		if err != nil {
			return deletion.Error(err, opts.ref.ID, opts.commentID, host, deletion.Hide)
		}
		if c.IssueIDReadable != "" {
			issueID = c.IssueIDReadable
		}
	}
	if opts.exporter != nil {
		return opts.exporter.Write(f.IOStreams, deletion.Result{ID: opts.commentID, Issue: issueID, Deleted: true, Permanent: opts.permanent})
	}
	if f.IOStreams.IsStderrTTY() {
		verb := "Deleted"
		if opts.permanent {
			verb = "Permanently deleted"
		}
		fmt.Fprintf(f.IOStreams.ErrOut, "%s %s comment %s from %s\n", f.IOStreams.ErrColorScheme().SuccessIcon(), verb, opts.commentID, issueID)
	}
	return nil
}
