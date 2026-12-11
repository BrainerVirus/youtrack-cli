// Package shared holds what the issue commands have in common: issue
// arguments, the --json field contract and issue URLs.
package shared

import (
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
	"github.com/BrainerVirus/youtrack-cli/internal/hosts"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// IssueFields are the --json fields of an issue.
var IssueFields = []string{
	"id", "idReadable", "summary", "description", "project", "state", "priority",
	"assignee", "reporter", "created", "updated", "resolved", "tags", "url", "customFields",
}

// IssueFieldsHelp documents IssueFields for command help.
const IssueFieldsHelp = `  id            database ID, e.g. 2-1234
  idReadable    readable ID, e.g. APP-123
  summary       title
  description   description source text
  project       {shortName, name}
  state         value of the State field
  priority      value of the Priority field
  assignee      {login, fullName} from the Assignee field, or null
  reporter      {login, fullName}
  created       creation time (RFC 3339, UTC)
  updated       last update time (RFC 3339, UTC)
  resolved      resolution time, or null when unresolved
  tags          tag names
  url           issue web URL
  customFields  [{name, kind, value}]: kind is enum, state, user, group,
                version, build, owned, period, date, datetime, text, simple
                or unknown;
                value is null, a value, or an array for multi-value fields`

var idPattern = regexp.MustCompile(`^(?:[A-Za-z][A-Za-z0-9_]*-[0-9]+|[0-9]+-[0-9]+)$`)

// Ref is an issue named on the command line.
type Ref struct {
	ID string
	// ServiceURL is set when the issue was given as a URL.
	ServiceURL string
}

// ParseRef accepts a readable ID (APP-123), a database ID (2-1234) or an
// issue URL such as https://acme.youtrack.cloud/issue/APP-123/some-slug or
// https://acme.youtrack.cloud/projects/APP/issues/APP-123, with any query or
// fragment. A URL pasted without its scheme (acme.youtrack.cloud/issue/APP-123)
// is read as https when it starts with a host name and has an issue path.
func ParseRef(arg string) (Ref, error) {
	raw := arg
	if !strings.Contains(arg, "://") {
		if idPattern.MatchString(arg) {
			return Ref{ID: arg}, nil
		}
		if !schemelessURL.MatchString(arg) {
			return Ref{}, clierr.FlagErrorf("invalid issue %q: expected an ID such as APP-123 or an issue URL", arg)
		}
		raw = "https://" + arg
	}
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" {
		return Ref{}, clierr.FlagErrorf("invalid issue URL %q", arg)
	}
	m := issuePath.FindStringSubmatch(u.Path)
	if m == nil {
		m = projectIssuePath.FindStringSubmatch(u.Path)
	}
	if m == nil || !idPattern.MatchString(m[2]) {
		return Ref{}, clierr.FlagErrorf("invalid issue URL %q: expected .../issue/APP-123 or .../projects/APP/issues/APP-123", arg)
	}
	return Ref{ID: m[2], ServiceURL: u.Scheme + "://" + u.Host + m[1]}, nil
}

// schemelessURL is a pasted URL without its scheme: a host name with a dot,
// or any host name with a port, then a path.
var schemelessURL = regexp.MustCompile(`^(?:[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)+(?::[0-9]+)?|(?:[\p{L}\p{N}-]+|\[[0-9A-Fa-f:.]+\]):[0-9]+)/\S*$`)

// Issue web paths: [prefix]/issue/APP-123[/slug] and
// [prefix]/projects/APP/issues/APP-123[/slug]. The first group is the
// service path prefix, the second the issue ID.
var (
	issuePath        = regexp.MustCompile(`^(.*?)/issue/([^/]+)(?:/.*)?$`)
	projectIssuePath = regexp.MustCompile(`^(.*?)/projects/[^/]+/issues/([^/]+)(?:/.*)?$`)
)

// UseRefHost points f at the host of an issue URL. A --host or $YTRACK_HOST
// naming a different host is a usage error. When sendsToken is set and
// $YTRACK_TOKEN is in use, the URL's host must be a logged-in host in
// hosts.yml or be named by --host or $YTRACK_HOST: a pasted link must not
// pick where the token goes.
func UseRefHost(f *cmdutil.Factory, ref Ref, sendsToken bool) error {
	if ref.ServiceURL == "" {
		return nil
	}
	want, err := hosts.Parse(ref.ServiceURL)
	if err != nil {
		return clierr.FlagErrorWrap(err)
	}
	for _, src := range []struct{ name, value string }{{"--host", f.HostFlag}, {"YTRACK_HOST", os.Getenv("YTRACK_HOST")}} {
		if src.value == "" {
			continue
		}
		have, err := hosts.Parse(src.value)
		if err != nil {
			return clierr.FlagErrorWrap(err)
		}
		if have.Key != want.Key {
			return clierr.FlagErrorf("the issue URL is on %s but %s is %s", want.Key, src.name, have.Key)
		}
		return nil // named explicitly: the normal host and token rules apply
	}
	cfg, err := f.Config()
	if err != nil {
		return err
	}
	if sendsToken && os.Getenv("YTRACK_TOKEN") != "" && cfg.Host(want.Key) == nil {
		return fmt.Errorf("refusing to send YTRACK_TOKEN to %s, which is not a logged-in host; pass --host %s to allow it", want.Key, want.Key)
	}
	if cfg.Host(want.Key) != nil && f.FencedHere(cfg, want.Key) {
		return clierr.FlagErrorf("the issue URL is on %[1]s, which `auth paths` ties to other folders; pass --host %[1]s to use it here, or tie this folder to it with `ytrack auth paths add '<dir>/**' --host %[1]s`", want.Key)
	}
	f.UseURLHost(ref.ServiceURL)
	return nil
}

// IssueURL is the web URL of an issue.
func IssueURL(host hosts.Host, id string) string {
	return host.URL + "/issue/" + url.PathEscape(id)
}

// CommentURL is the web URL of a comment.
func CommentURL(host hosts.Host, issueID, commentID string) string {
	return IssueURL(host, issueID) + "#focus=Comments-" + commentID + ".0-0"
}

// NotFound turns a 404 for issue id into a clear message. When more than one
// host is logged in, it also says why host was chosen; it never names another
// host (only Factory.WithIssueHost adds "try --host", see there).
func NotFound(err error, id string, host hosts.Host) error {
	if apiErr, ok := errors.AsType[*transport.APIError](err); ok && apiErr.StatusCode == http.StatusNotFound {
		return NotFoundf(apiErr, "issue %s not found on %s (or you cannot see it)", id, host.Key)
	}
	return err
}

// NotFoundf formats a not-found message, followed by the host that answered and why,
// and keeps the 404 underneath, so Factory.WithIssueHost still sees it.
func NotFoundf(apiErr *transport.APIError, format string, args ...any) error {
	return &notFoundError{msg: fmt.Sprintf(format, args...) + apiErr.HostHint(), err: apiErr}
}

type notFoundError struct {
	msg string
	err error
}

func (e *notFoundError) Error() string { return e.msg }
func (e *notFoundError) Unwrap() error { return e.err }

// Attrs returns the adapter attributes needed for the requested --json
// fields plus extra.
func Attrs(jsonFields []string, extra ...string) []string {
	out := slices.Clone(extra)
	for _, f := range jsonFields {
		if slices.Contains(adapter.IssueFields, f) && !slices.Contains(out, f) {
			out = append(out, f)
		}
	}
	return out
}

// Issue exports an adapter.Issue under the --json field names.
type Issue struct {
	adapter.Issue
	Host     hosts.Host
	Comments []adapter.Comment
	// CommentFiles holds each comment's attachments by comment ID; the
	// comments field lists them (an empty list for a comment without any).
	CommentFiles map[string][]adapter.Attachment
}

func (i Issue) ExportData(fields []string) map[string]any {
	out := make(map[string]any, len(fields))
	for _, f := range fields {
		out[f] = i.field(f)
	}
	return out
}

func (i Issue) field(name string) any {
	switch name {
	case "id":
		return i.ID
	case "idReadable":
		return i.IDReadable
	case "summary":
		return i.Summary
	case "description":
		return i.Description
	case "project":
		if i.Project == nil {
			return nil
		}
		return map[string]any{"shortName": i.Project.ShortName, "name": i.Project.Name}
	case "state":
		return i.State()
	case "priority":
		return i.Priority()
	case "assignee":
		return exportUser(i.Assignee())
	case "reporter":
		return exportUser(i.Reporter)
	case "created":
		return exportTime(i.Created)
	case "updated":
		return exportTime(i.Updated)
	case "resolved":
		if i.Resolved == nil {
			return nil
		}
		return exportTime(*i.Resolved)
	case "tags":
		return nonNil(i.Tags)
	case "url":
		return IssueURL(i.Host, i.IDReadable)
	case "customFields":
		cfs := make([]map[string]any, len(i.CustomFields))
		for n, cf := range i.CustomFields {
			cfs[n] = map[string]any{"name": cf.Name, "kind": cf.Kind, "value": cf.Export()}
		}
		return cfs
	case "comments":
		cs := make([]map[string]any, len(i.Comments))
		for n, c := range i.Comments {
			cs[n] = Comment{Comment: c, Host: i.Host, IssueID: i.IDReadable, Files: i.CommentFiles[c.ID]}.ExportData(CommentFields)
		}
		return cs
	}
	return nil
}

func exportAttachments(list []adapter.Attachment) []map[string]any {
	out := make([]map[string]any, len(list))
	for n, a := range list {
		out[n] = map[string]any{"name": a.Name, "id": a.ID, "size": a.Size, "mimeType": a.MimeType}
	}
	return out
}

func exportUser(u *adapter.User) any {
	if u == nil {
		return nil
	}
	return u.Export()
}

func exportTime(t time.Time) any {
	if t.IsZero() {
		return nil
	}
	return t.UTC().Format(time.RFC3339)
}

func nonNil(s []string) []string {
	if s == nil {
		return []string{}
	}
	return s
}
