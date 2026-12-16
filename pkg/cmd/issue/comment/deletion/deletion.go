// Package deletion holds what `ytrack issue comment delete` and `restore`
// share: their --json result and their errors.
package deletion

import (
	"errors"
	"fmt"
	"net/http"

	"github.com/BrainerVirus/youtrack-cli/internal/hosts"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/shared"
)

// Fields lists the --json fields of issue comment delete and restore.
var Fields = []string{"id", "issue", "deleted", "permanent"}

// FieldsHelp documents Fields for the commands' help.
const FieldsHelp = `JSON fields:
  id         comment ID
  issue      readable ID of the issue (as given when it was deleted
             permanently)
  deleted    whether the comment is deleted now
  permanent  whether it was removed for good (--permanent)`

// Result is the state of a comment after delete or restore.
type Result struct {
	ID, Issue          string
	Deleted, Permanent bool
}

func (r Result) ExportData(fields []string) map[string]any {
	all := map[string]any{"id": r.ID, "issue": r.Issue, "deleted": r.Deleted, "permanent": r.Permanent}
	out := make(map[string]any, len(fields))
	for _, f := range fields {
		out[f] = all[f]
	}
	return out
}

// Action is what was asked of the comment, for its error.
type Action int

const (
	// Hide sets the comment's deleted flag, as the web UI's Delete does.
	Hide Action = iota
	// Restore clears it.
	Restore
	// Remove deletes the comment from YouTrack (--permanent).
	Remove
)

// Error explains a failed delete or restore: a 404 as a missing comment,
// a 403 with the permission the action needs.
func Error(err error, issueID, commentID string, host hosts.Host, a Action) error {
	apiErr, ok := errors.AsType[*transport.APIError](err)
	if !ok || apiErr.StatusCode != http.StatusForbidden {
		return shared.CommentNotFound(err, issueID, commentID, host)
	}
	switch a {
	case Remove:
		return fmt.Errorf("cannot permanently delete comment %s on %s: you lack the right to delete comments permanently; "+
			"delete it without --permanent, which hides it and can be undone (%w)", commentID, issueID, err)
	case Restore:
		return fmt.Errorf("cannot restore comment %s on %s: restoring needs the Delete Comment permission for your own comment, "+
			"Delete Not Own Comment for someone else's (%w)", commentID, issueID, err)
	default:
		return fmt.Errorf("cannot delete comment %s on %s: deleting needs the Delete Comment permission for your own comment, "+
			"Delete Not Own Comment for someone else's (%w)", commentID, issueID, err)
	}
}
