package adapter

import (
	"context"
	"fmt"
	"net/http"
	"net/url"
	"strings"

	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/transport"
)

// LinkType is an issue link type. A directed type has two phrases, one for
// each end (Depend: "is required for" and "depends on"); an undirected type
// has one (Relates: "relates to") and an empty TargetToSource. The phrases
// are the type's own; the Localized ones are what YouTrack shows in the
// instance's language ("depende de"), empty when it has none.
type LinkType struct {
	ID                      string `json:"id"`
	Name                    string `json:"name"`
	SourceToTarget          string `json:"sourceToTarget"`
	TargetToSource          string `json:"targetToSource"`
	Directed                bool   `json:"directed"`
	LocalizedName           string `json:"localizedName"`
	LocalizedSourceToTarget string `json:"localizedSourceToTarget"`
	LocalizedTargetToSource string `json:"localizedTargetToSource"`
}

// Link directions, as YouTrack names them: an issue is the source of an
// OUTWARD link and the target of an INWARD one; an undirected link is BOTH.
const (
	LinkOutward = "OUTWARD"
	LinkInward  = "INWARD"
	LinkBoth    = "BOTH"
)

// LinkEnd is one end of a link type, as seen from an issue: the phrase that
// reads "<issue> <phrase> <other issue>", its direction, and the ID of the
// issue's link collection for it (the type ID, with an "s" suffix for
// OUTWARD and a "t" suffix for INWARD).
type LinkEnd struct {
	Type      LinkType
	Phrase    string
	Direction string
	LinkID    string
	// LocalizedPhrase is Phrase in the instance's language, or "".
	LocalizedPhrase string
}

// Ends returns the ends of a link type: OUTWARD then INWARD for a directed
// type, a single BOTH for an undirected one.
func (t LinkType) Ends() []LinkEnd {
	if !t.Directed {
		return []LinkEnd{{Type: t, Phrase: t.SourceToTarget, Direction: LinkBoth, LinkID: t.ID, LocalizedPhrase: t.LocalizedSourceToTarget}}
	}
	return []LinkEnd{
		{Type: t, Phrase: t.SourceToTarget, Direction: LinkOutward, LinkID: t.ID + "s", LocalizedPhrase: t.LocalizedSourceToTarget},
		{Type: t, Phrase: t.TargetToSource, Direction: LinkInward, LinkID: t.ID + "t", LocalizedPhrase: t.LocalizedTargetToSource},
	}
}

// IssueLink is the issues linked to an issue through one end of a link
// type.
type IssueLink struct {
	LinkEnd
	// Issues are the readable IDs of the linked issues.
	Issues []string
}

const (
	linkTypeFields  = "id,name,sourceToTarget,targetToSource,directed,localizedName,localizedSourceToTarget,localizedTargetToSource"
	issueLinkFields = "id,direction,linkType(" + linkTypeFields + "),issues(idReadable)"
)

// ListLinkTypes returns the link types of the instance.
func ListLinkTypes(ctx context.Context, c *transport.Client) ([]LinkType, error) {
	return transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]LinkType, error) {
		var page []LinkType
		err := c.GetJSON(ctx, fmt.Sprintf("/api/issueLinkTypes?fields=%s&$skip=%d&$top=%d", linkTypeFields, skip, top), &page)
		return page, err
	})
}

// ListIssueLinks returns an issue's links, one per link type end, those
// with no issues included.
func ListIssueLinks(ctx context.Context, c *transport.Client, issueID string) ([]IssueLink, error) {
	type wire struct {
		ID        string   `json:"id"`
		Direction string   `json:"direction"`
		LinkType  LinkType `json:"linkType"`
		Issues    []struct {
			IDReadable string `json:"idReadable"`
		} `json:"issues"`
	}
	ws, err := transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]wire, error) {
		var page []wire
		err := c.GetJSON(ctx, fmt.Sprintf("/api/issues/%s/links?fields=%s&$skip=%d&$top=%d", url.PathEscape(issueID), issueLinkFields, skip, top), &page)
		return page, err
	})
	if err != nil {
		return nil, err
	}
	out := make([]IssueLink, len(ws))
	for i, w := range ws {
		phrase := w.LinkType.SourceToTarget
		if w.Direction == LinkInward {
			phrase = w.LinkType.TargetToSource
		}
		l := IssueLink{LinkEnd: LinkEnd{Type: w.LinkType, Phrase: phrase, Direction: w.Direction, LinkID: w.ID}, Issues: []string{}}
		for _, is := range w.Issues {
			l.Issues = append(l.Issues, is.IDReadable)
		}
		out[i] = l
	}
	return out, nil
}

// LinkMatch is the link type end a --type phrase names.
type LinkMatch struct {
	End LinkEnd
	// Alias is set when the phrase was the end's phrase (or an undirected
	// type's name) in the instance's language, not its own.
	Alias bool
	// Ambiguous describes each end the phrase names, when it names more
	// than one and one of them by a localized phrase.
	Ambiguous []string
}

// FindLinkEnd finds the link type end that phrase names, ignoring case and
// surrounding space: a phrase of a directed type picks its direction, and an
// undirected type also answers to its name. The localized phrases and name
// (in the instance's language) count too. A directed type's name matches
// nothing, because it does not say which way the link goes. ok is false
// when no end, or more than one, matches; Ambiguous then says which, when a
// localized phrase is among them.
func FindLinkEnd(types []LinkType, phrase string) (m LinkMatch, ok bool) {
	phrase = strings.TrimSpace(phrase)
	is := func(s string) bool { return s != "" && strings.EqualFold(s, phrase) }
	var found []LinkMatch
	alias := false
	for _, t := range types {
		for _, e := range t.Ends() {
			own := is(e.Phrase) || (!t.Directed && is(t.Name))
			local := is(e.LocalizedPhrase) || (!t.Directed && is(t.LocalizedName))
			if !own && !local {
				continue
			}
			found = append(found, LinkMatch{End: e, Alias: !own})
			alias = alias || !own
		}
	}
	switch {
	case len(found) == 1:
		return found[0], true
	case len(found) > 1 && alias:
		for _, f := range found {
			d := fmt.Sprintf("%q", f.End.Phrase)
			if f.Alias {
				d = fmt.Sprintf("%q (shown as %q)", f.End.Phrase, f.End.LocalizedPhrase)
			}
			m.Ambiguous = append(m.Ambiguous, d)
		}
	}
	return m, false
}

// LinkedIssue is an issue on one end of an issue's link.
type LinkedIssue struct {
	ID         string `json:"id"`
	IDReadable string `json:"idReadable"`
}

// LinkedIssues returns the issues linked to an issue through the link with
// that ID (see LinkEnd.LinkID).
func LinkedIssues(ctx context.Context, c *transport.Client, issueID, linkID string) ([]LinkedIssue, error) {
	return transport.Paginate(ctx, c, 0, PageSize, 0, func(ctx context.Context, skip, top int) ([]LinkedIssue, error) {
		var page []LinkedIssue
		err := c.GetJSON(ctx, fmt.Sprintf("%s?fields=id,idReadable&$skip=%d&$top=%d", linkIssuesPath(issueID, linkID), skip, top), &page)
		return page, err
	})
}

// AddLink links target, a readable or database issue ID, to an issue
// through the link with that ID. Adding a link that exists is a no-op.
func AddLink(ctx context.Context, c *transport.Client, issueID, linkID, target string) error {
	body := map[string]string{"idReadable": target}
	if databaseID(target) {
		body = map[string]string{"id": target}
	}
	return c.SendJSON(ctx, http.MethodPost, linkIssuesPath(issueID, linkID)+"?fields=id", body, nil)
}

// RemoveLink removes target, which must be a database issue ID (YouTrack
// answers 404 for a readable one), from the issue's link with that ID.
func RemoveLink(ctx context.Context, c *transport.Client, issueID, linkID, targetDatabaseID string) error {
	return c.Delete(ctx, linkIssuesPath(issueID, linkID)+"/"+url.PathEscape(targetDatabaseID))
}

func linkIssuesPath(issueID, linkID string) string {
	return "/api/issues/" + url.PathEscape(issueID) + "/links/" + url.PathEscape(linkID) + "/issues"
}
