package adapter

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"

	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter/customfields"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
)

// ProjectInfo is a project ytrack can create issues in.
type ProjectInfo struct {
	ID        string
	ShortName string
	Name      string
	Archived  bool
}

// ListProjects returns the projects the user can see.
func ListProjects(ctx context.Context, c *transport.Client) ([]ProjectInfo, error) {
	type wire struct {
		ID        string `json:"id"`
		ShortName string `json:"shortName"`
		Name      string `json:"name"`
		Archived  bool   `json:"archived"`
	}
	ws, err := transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]wire, error) {
		var page []wire
		err := c.GetJSON(ctx, fmt.Sprintf("/api/admin/projects?fields=id,shortName,name,archived&$skip=%d&$top=%d", skip, top), &page)
		return page, err
	})
	out := make([]ProjectInfo, len(ws))
	for i, w := range ws {
		out[i] = ProjectInfo(w)
	}
	return out, err
}

// HasProject reports whether the user can see a project with shortName
// (case-insensitive) on c's host. It pages through the documented project
// list with fields=shortName and stops at the first match.
func HasProject(ctx context.Context, c *transport.Client, shortName string) (bool, error) {
	found := false
	_, err := transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]struct{}, error) {
		var page []struct {
			ShortName string `json:"shortName"`
		}
		if err := c.GetJSON(ctx, fmt.Sprintf("/api/admin/projects?fields=shortName&$skip=%d&$top=%d", skip, top), &page); err != nil {
			return nil, err
		}
		for _, p := range page {
			if strings.EqualFold(p.ShortName, shortName) {
				found = true
				return nil, nil // an empty page ends the paging
			}
		}
		return make([]struct{}, len(page)), nil
	})
	return found, err
}

// ProjectFields returns the custom field definitions of a project, by
// database ID.
func ProjectFields(ctx context.Context, c *transport.Client, projectID string) ([]customfields.Definition, error) {
	return transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]customfields.Definition, error) {
		var page []customfields.Definition
		err := c.GetJSON(ctx, fmt.Sprintf("/api/admin/projects/%s/customFields?fields=%s&$skip=%d&$top=%d",
			url.PathEscape(projectID), customfields.DefinitionProjection, skip, top), &page)
		return page, err
	})
}

// ProjectFieldSettings returns the custom field definitions of a project,
// by database ID, with their default values (see
// customfields.SettingsProjection).
func ProjectFieldSettings(ctx context.Context, c *transport.Client, projectID string) ([]customfields.Definition, error) {
	return transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]customfields.Definition, error) {
		var page []customfields.Definition
		err := c.GetJSON(ctx, fmt.Sprintf("/api/admin/projects/%s/customFields?fields=%s&$skip=%d&$top=%d",
			url.PathEscape(projectID), customfields.SettingsProjection, skip, top), &page)
		return page, err
	})
}

// issueDefinitionsFields is the fields= projection that reads a project's
// custom field definitions through an issue's own custom fields.
const issueDefinitionsFields = "customFields(projectCustomField(" + customfields.DefinitionProjection + "))"

type wireIssueDefinitions struct {
	Project *struct {
		ShortName string `json:"shortName"`
	} `json:"project"`
	CustomFields []struct {
		ProjectCustomField *customfields.Definition `json:"projectCustomField"`
	} `json:"customFields"`
}

func (w wireIssueDefinitions) defs() []customfields.Definition {
	out := []customfields.Definition{}
	for _, cf := range w.CustomFields {
		if cf.ProjectCustomField != nil && cf.ProjectCustomField.Name != "" {
			out = append(out, *cf.ProjectCustomField)
		}
	}
	return out
}

// IssueFieldDefinitions returns the custom field definitions of an issue's
// project as the issue's own custom fields reference them. Unlike
// ProjectFields, which reads the project's settings, it needs only read
// access to the issue.
func IssueFieldDefinitions(ctx context.Context, c *transport.Client, issueID string) ([]customfields.Definition, error) {
	var w wireIssueDefinitions
	if err := c.GetJSON(ctx, "/api/issues/"+url.PathEscape(issueID)+"?fields="+issueDefinitionsFields, &w); err != nil {
		return nil, err
	}
	return w.defs(), nil
}

// ProjectIssueFieldDefinitions returns the custom field definitions of a
// project as one of its issues references them, or none when the user can
// see no issue in it. YouTrack's "project:" also matches a project's full
// name, so an issue of another project counts as none.
func ProjectIssueFieldDefinitions(ctx context.Context, c *transport.Client, shortName string) ([]customfields.Definition, error) {
	var page []wireIssueDefinitions
	q := url.QueryEscape("project: {" + shortName + "}")
	if err := c.GetJSON(ctx, "/api/issues?query="+q+"&fields=project(shortName),"+issueDefinitionsFields+"&$top=1", &page); err != nil {
		return nil, err
	}
	if len(page) == 0 || page[0].Project == nil || !strings.EqualFold(page[0].Project.ShortName, shortName) {
		return []customfields.Definition{}, nil
	}
	return page[0].defs(), nil
}

// ProjectFieldUsers returns the users a project's user field accepts.
func ProjectFieldUsers(ctx context.Context, c *transport.Client, projectID, fieldID string) ([]customfields.User, error) {
	var raw json.RawMessage
	err := c.GetJSON(ctx, fmt.Sprintf("/api/admin/projects/%s/customFields/%s?fields=%s",
		url.PathEscape(projectID), url.PathEscape(fieldID), customfields.UsersProjection), &raw)
	if err != nil {
		return nil, err
	}
	return customfields.DecodeUsers(raw)
}

// Tag is an issue tag.
type Tag struct {
	ID   string
	Name string
	// Owner is the login of the user who owns the tag; "" when unknown.
	Owner string
}

// tagFields is the fields= projection Tag decodes.
const tagFields = "id,name,owner(login)"

type wireTag struct {
	ID    string `json:"id"`
	Name  string `json:"name"`
	Owner *struct {
		Login string `json:"login"`
	} `json:"owner"`
}

func (w wireTag) tag() Tag {
	t := Tag{ID: w.ID, Name: w.Name}
	if w.Owner != nil {
		t.Owner = w.Owner.Login
	}
	return t
}

// ListTags returns the tags the user can see.
func ListTags(ctx context.Context, c *transport.Client) ([]Tag, error) {
	ws, err := transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]wireTag, error) {
		var page []wireTag
		err := c.GetJSON(ctx, fmt.Sprintf("/api/tags?fields=%s&$skip=%d&$top=%d", tagFields, skip, top), &page)
		return page, err
	})
	out := make([]Tag, len(ws))
	for i, w := range ws {
		out[i] = w.tag()
	}
	return out, err
}

// CreateTag creates a tag called name, owned by the user.
func CreateTag(ctx context.Context, c *transport.Client, name string) (Tag, error) {
	var w wireTag
	err := c.SendJSON(ctx, http.MethodPost, "/api/tags?fields="+tagFields, map[string]string{"name": name}, &w)
	return w.tag(), err
}

// AddIssueTag tags an issue.
func AddIssueTag(ctx context.Context, c *transport.Client, issueID, tagID string) error {
	return c.SendJSON(ctx, http.MethodPost, "/api/issues/"+url.PathEscape(issueID)+"/tags?fields=id", map[string]string{"id": tagID}, nil)
}

// RemoveIssueTag removes a tag from an issue.
func RemoveIssueTag(ctx context.Context, c *transport.Client, issueID, tagID string) error {
	return c.Delete(ctx, "/api/issues/"+url.PathEscape(issueID)+"/tags/"+url.PathEscape(tagID))
}

// IssueChange is what CreateIssue or UpdateIssue writes. Nil and empty
// members are not sent, so an update changes only what is set.
type IssueChange struct {
	// ProjectID is the project's database ID; only CreateIssue sends it.
	ProjectID   string
	Summary     *string
	Description *string
	// CustomFields are IssueCustomField values from customfields.Encode.
	CustomFields []map[string]any
	// TagIDs tag a new issue; only CreateIssue sends them.
	TagIDs []string
}

// Empty reports whether an update would send nothing.
func (ch IssueChange) Empty() bool {
	return ch.Summary == nil && ch.Description == nil && len(ch.CustomFields) == 0
}

func (ch IssueChange) body(create bool) map[string]any {
	b := map[string]any{}
	if create {
		b["project"] = map[string]any{"id": ch.ProjectID}
		if len(ch.TagIDs) > 0 {
			tags := make([]map[string]any, len(ch.TagIDs))
			for i, id := range ch.TagIDs {
				tags[i] = map[string]any{"id": id}
			}
			b["tags"] = tags
		}
	}
	if ch.Summary != nil {
		b["summary"] = *ch.Summary
	}
	if ch.Description != nil {
		b["description"] = *ch.Description
	}
	if len(ch.CustomFields) > 0 {
		b["customFields"] = ch.CustomFields
	}
	return b
}

// CreateIssue creates an issue and returns it with attrs (IssueFields).
func CreateIssue(ctx context.Context, c *transport.Client, ch IssueChange, attrs []string) (Issue, error) {
	fields, _ := IssueProjection(attrs)
	var w wireIssue
	err := c.SendJSON(ctx, http.MethodPost, "/api/issues?fields="+fields, ch.body(true), &w)
	return w.domain(), err
}

// UpdateIssue changes only the attributes set in ch and returns the issue
// with attrs.
func UpdateIssue(ctx context.Context, c *transport.Client, id string, ch IssueChange, attrs []string) (Issue, error) {
	fields, _ := IssueProjection(attrs)
	var w wireIssue
	err := c.SendJSON(ctx, http.MethodPost, "/api/issues/"+url.PathEscape(id)+"?fields="+fields, ch.body(false), &w)
	return w.domain(), err
}

// Command is a YouTrack command applied to issues.
type Command struct {
	Query    string
	IssueIDs []string
	// Comment is added to the issues along with the command.
	Comment string
	// Silent suppresses the notifications the change would send.
	Silent bool
}

// ParsedCommand is one part of a command as YouTrack understood it.
type ParsedCommand struct {
	Description string `json:"description"`
	Error       bool   `json:"error"`
	Delete      bool   `json:"delete"`
}

const commandFields = "commands(description,error,delete)"

func (cmd Command) body(preview bool) map[string]any {
	issues := make([]map[string]string, len(cmd.IssueIDs))
	for i, id := range cmd.IssueIDs {
		if databaseID(id) {
			issues[i] = map[string]string{"id": id}
		} else {
			issues[i] = map[string]string{"idReadable": id}
		}
	}
	b := map[string]any{"query": cmd.Query, "issues": issues}
	if preview {
		b["caret"] = caret(cmd.Query)
		return b
	}
	if cmd.Comment != "" {
		b["comment"] = cmd.Comment
	}
	if cmd.Silent {
		b["silent"] = true
	}
	return b
}

// databaseID reports whether id is a database ID (2-1234), not APP-123.
func databaseID(id string) bool {
	head, _, ok := strings.Cut(id, "-")
	return ok && head != "" && strings.Trim(head, "0123456789") == ""
}

// ApplyCommand runs a command on its issues and returns how YouTrack parsed it.
func ApplyCommand(ctx context.Context, c *transport.Client, cmd Command) ([]ParsedCommand, error) {
	var w struct {
		Commands []ParsedCommand `json:"commands"`
	}
	err := c.SendJSON(ctx, http.MethodPost, "/api/commands?fields="+commandFields, cmd.body(false), &w)
	return w.Commands, err
}

// PreviewCommand asks YouTrack how it would parse a command for its issues,
// without applying it (the command assist endpoint).
func PreviewCommand(ctx context.Context, c *transport.Client, cmd Command) ([]ParsedCommand, error) {
	var w struct {
		Commands []ParsedCommand `json:"commands"`
	}
	err := c.SendJSON(ctx, http.MethodPost, "/api/commands/assist?fields="+commandFields, cmd.body(true), &w)
	return w.Commands, err
}
