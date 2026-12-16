// Package restore implements `ytrack issue comment restore`.
package restore

import (
	"fmt"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/output"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/comment/deletion"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/shared"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

type options struct {
	ref       shared.Ref
	commentID string
	exporter  *output.Exporter
}

// NewCmdRestore returns the comment restore command.
func NewCmdRestore(f *cmdutil.Factory) *cobra.Command {
	opts := &options{}
	cmd := &cobra.Command{
		Use:   "restore {<id> | <url>} <comment-id>",
		Short: "Restore a deleted comment",
		Long: `Bring back a comment deleted with "ytrack issue comment delete" or in the
YouTrack web UI, so it shows on the issue again. A comment deleted with
--permanent is gone and cannot be restored.

This needs the Delete Comment permission for your own comments and Delete
Not Own Comment for other people's.

` + deletion.FieldsHelp,
		Example:           `  $ ytrack issue comment restore APP-123 4-17`,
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
			if err := shared.UseRefHost(f, ref, true); err != nil {
				return err
			}
			return f.WithIssueHostForWrite(cmd.Context(), ref.ID, func() error { return run(cmd, f, opts) })
		},
	}
	cmdutil.AddJSONFlags(cmd, &opts.exporter, deletion.Fields)
	return cmd
}

func run(cmd *cobra.Command, f *cmdutil.Factory, opts *options) error {
	client, host, err := f.APIClient()
	if err != nil {
		return err
	}
	c, err := adapter.RestoreComment(cmd.Context(), client, opts.ref.ID, opts.commentID)
	if err != nil {
		return deletion.Error(err, opts.ref.ID, opts.commentID, host, deletion.Restore)
	}
	issueID := c.IssueIDReadable
	if issueID == "" {
		issueID = opts.ref.ID
	}
	if opts.exporter != nil {
		return opts.exporter.Write(f.IOStreams, deletion.Result{ID: opts.commentID, Issue: issueID, Deleted: c.Deleted})
	}
	if f.IOStreams.IsStderrTTY() {
		fmt.Fprintf(f.IOStreams.ErrOut, "%s Restored comment %s on %s\n", f.IOStreams.ErrColorScheme().SuccessIcon(), opts.commentID, issueID)
	}
	return nil
}
