package adapter_test

import (
	"encoding/json"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
	"github.com/BrainerVirus/youtrack-cli/internal/youtrack/adapter/customfields"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/activities"
	commentdeletion "github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/comment/deletion"
	commentedit "github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/comment/edit"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/link"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/shared"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/toggle"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/issue/watchers"
	projectfields "github.com/BrainerVirus/youtrack-cli/pkg/cmd/project/fields"
	querylist "github.com/BrainerVirus/youtrack-cli/pkg/cmd/query/list"
	tagshared "github.com/BrainerVirus/youtrack-cli/pkg/cmd/tag/shared"
	workitemreport "github.com/BrainerVirus/youtrack-cli/pkg/cmd/workitem/report"
	workitem "github.com/BrainerVirus/youtrack-cli/pkg/cmd/workitem/shared"
)

// contractFile is the hand-written list of the REST API surface ytrack uses.
var contractFile = filepath.Join("..", "..", "..", "api", "contract", "youtrack-contract.json")

type endpoint struct {
	Method   string   `json:"method"`
	Path     string   `json:"path"`
	Query    []string `json:"query"`
	Response string   `json:"response"`
	// Body is "reference" when the request body names an existing entity
	// to add to a collection rather than writing attributes.
	Body string `json:"body"`
}

type contract struct {
	Endpoints []endpoint `json:"endpoints"`
	// Undocumented are endpoints ytrack needs that /api/openapi.json does
	// not list, so the openapi check skips them.
	Undocumented []endpoint `json:"undocumented"`
	// Files are signed file URLs YouTrack returns, fetched as given; they
	// are outside /api/openapi.json.
	Files []endpoint `json:"files"`
	// Types maps an entity to its attributes and the entities each may hold.
	Types map[string]map[string][]string `json:"types"`
	// UndocumentedTypes are Types of undocumented endpoints' entities,
	// which /api/openapi.json does not describe, so the openapi check
	// skips them.
	UndocumentedTypes map[string]map[string][]string `json:"undocumentedTypes"`
	// Subtypes lists, by entity, the $type values ytrack writes for it.
	Subtypes map[string][]string `json:"subtypes"`
	// Writes lists, by entity, the attributes ytrack sets at the top level
	// of a JSON request body.
	Writes map[string][]string `json:"writes"`
	// ReadOnlyWrites are written attributes the OpenAPI description marks
	// readOnly although YouTrack accepts them, each with its evidence.
	ReadOnlyWrites map[string]map[string]string `json:"readOnlyWrites"`
}

func loadContract(t *testing.T) *contract {
	t.Helper()
	b, err := os.ReadFile(contractFile)
	if err != nil {
		t.Fatalf("reading the contract: %v", err)
	}
	var c contract
	if err := json.Unmarshal(b, &c); err != nil {
		t.Fatalf("parsing the contract: %v", err)
	}
	return &c
}

// endpoint finds the contract entry for a request path under /api,
// preferring literal segments (/users/me over /users/{id}).
func (c *contract) endpoint(method, apiPath string) (endpoint, bool) {
	segs := strings.Split(strings.TrimPrefix(apiPath, "/api"), "/")
	var best endpoint
	bestVars := len(segs) + 1
	for _, e := range slices.Concat(c.Endpoints, c.Undocumented, c.Files) {
		ts := strings.Split(e.Path, "/")
		if e.Method != method || len(ts) != len(segs) {
			continue
		}
		ok := true
		for i := range ts {
			if ts[i] != segs[i] && !strings.HasPrefix(ts[i], "{") {
				ok = false
				break
			}
		}
		if vars := strings.Count(e.Path, "{"); ok && vars < bestVars {
			best, bestVars = e, vars
		}
	}
	return best, best.Path != ""
}

// checkProjection reports attributes in p that none of the types has, and
// nested projections on scalar attributes.
func (c *contract) checkProjection(types []string, p cmdtest.Projection, path string) []string {
	var problems []string
	names := make([]string, 0, len(p))
	for n := range p {
		names = append(names, n)
	}
	sort.Strings(names)
	for _, attr := range names {
		var next []string
		found := false
		for _, ty := range types {
			holds, ok := c.Types[ty][attr]
			if !ok {
				holds, ok = c.UndocumentedTypes[ty][attr]
			}
			if !ok {
				continue
			}
			found = true
			for _, h := range holds {
				if !slices.Contains(next, h) {
					next = append(next, h)
				}
			}
		}
		switch {
		case !found:
			problems = append(problems, path+attr+" is not an attribute of "+strings.Join(types, "|"))
		case p[attr] != nil && len(next) == 0:
			problems = append(problems, path+attr+" is not an entity but has a nested projection")
		case p[attr] != nil:
			problems = append(problems, c.checkProjection(next, p[attr], path+attr+".")...)
		}
	}
	return problems
}

// checkBody reports attributes of a JSON request body that the endpoint's
// entity does not have: ytrack writes only attributes it could read back.
func (c *contract) checkBody(e endpoint, body string) []string {
	var v any
	if err := json.Unmarshal([]byte(body), &v); err != nil {
		return []string{"not JSON: " + err.Error()}
	}
	m, ok := v.(map[string]any)
	if !ok || e.Response == "" {
		return []string{"unexpected body"}
	}
	return append(c.checkProjection([]string{e.Response}, bodyProjection(m), ""), c.checkTypes([]string{e.Response}, m, "")...)
}

// checkWrites returns the attributes a JSON request body sets, as
// "Entity.attribute", and those the contract does not list under writes.
// A reference body writes nothing.
func (c *contract) checkWrites(e endpoint, body string) (written, problems []string) {
	var m map[string]any
	if e.Body == "reference" || json.Unmarshal([]byte(body), &m) != nil {
		return nil, nil
	}
	for k := range m {
		if k == "$type" {
			continue
		}
		attr := e.Response + "." + k
		written = append(written, attr)
		if !slices.Contains(c.Writes[e.Response], k) {
			problems = append(problems, "writes "+attr+", which the contract does not list under writes")
		}
	}
	sort.Strings(problems)
	return written, problems
}

// checkTypes reports $type values in a request body that the contract does
// not list as a subtype of the entity at that position.
func (c *contract) checkTypes(types []string, v any, path string) []string {
	var problems []string
	switch t := v.(type) {
	case []any:
		for _, e := range t {
			problems = append(problems, c.checkTypes(types, e, path)...)
		}
	case map[string]any:
		if wt, ok := t["$type"].(string); ok && !slices.ContainsFunc(types, func(ty string) bool {
			return ty == wt || slices.Contains(c.Subtypes[ty], wt)
		}) {
			problems = append(problems, path+"$type "+wt+" is not a listed subtype of "+strings.Join(types, "|"))
		}
		for k, sub := range t {
			var next []string
			for _, ty := range types {
				next = append(next, c.Types[ty][k]...)
			}
			if len(next) > 0 {
				problems = append(problems, c.checkTypes(next, sub, path+k+".")...)
			}
		}
	}
	return problems
}

// bodyProjection turns a JSON object into the projection of its attributes,
// merging the objects in arrays. $type is left out: every entity has it.
func bodyProjection(m map[string]any) cmdtest.Projection {
	p := cmdtest.Projection{}
	for k, v := range m {
		if k == "$type" {
			continue
		}
		p[k] = valueProjection(v)
	}
	return p
}

func valueProjection(v any) cmdtest.Projection {
	switch t := v.(type) {
	case map[string]any:
		return bodyProjection(t)
	case []any:
		var merged cmdtest.Projection
		for _, e := range t {
			if sub := valueProjection(e); sub != nil {
				merged = mergeProjection(merged, sub)
			}
		}
		return merged
	}
	return nil
}

// mergeProjection merges b into a, keeping nested attributes of both.
func mergeProjection(a, b cmdtest.Projection) cmdtest.Projection {
	if a == nil {
		a = cmdtest.Projection{}
	}
	for k, v := range b {
		if v == nil {
			if _, ok := a[k]; !ok {
				a[k] = nil
			}
			continue
		}
		a[k] = mergeProjection(a[k], v)
	}
	return a
}

func TestRequestsMatchTheContract(t *testing.T) {
	c := loadContract(t)

	env := cmdtest.New(t)
	// ytrack doctor looks at the home, state and data folders.
	home := t.TempDir()
	for k, v := range map[string]string{
		"HOME": home, "USERPROFILE": home, "XDG_STATE_HOME": filepath.Join(home, "state"),
		"XDG_DATA_HOME": filepath.Join(home, "data"), "XDG_CONFIG_HOME": filepath.Join(home, "config"),
		"LocalAppData": filepath.Join(home, "local"),
	} {
		t.Setenv(k, v)
	}
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	yt.SeedSampleWorkItems()
	yt.SeedSampleProjects()
	yt.SeedSampleAttachments()
	yt.SeedSampleHistory()
	yt.CountPending = 1
	env.Login(yt)
	shot := filepath.Join(t.TempDir(), "shot.png")
	if err := os.WriteFile(shot, []byte("\x89PNG"), 0o600); err != nil {
		t.Fatal(err)
	}
	allIssue := strings.Join(shared.IssueFields, ",")
	allWorkItem := strings.Join(workitem.Fields, ",")
	runs := [][]string{
		{"issue", "list", "-q", "#Unresolved", "--project", "NSR"},
		{"issue", "list", "--json", allIssue},
		{"issue", "list", "--json", "state,priority,assignee"},
		{"issue", "view", "NSR-40", "--comments"},
		{"issue", "view", "NSR-40", "--json", allIssue + ",comments"},
		{"issue", "comment", "NSR-40", "--body", "contract"},
		{"issue", "comment", "NSR-40", "--body", "![](shot.png)", "--attach", shot},
		{"issue", "attach", "NSR-40", shot, "--json", "name,id,size,mimeType"},
		{"issue", "attachments", "NSR-40", "--json", strings.Join(shared.AttachmentFields, ",")},
		{"issue", "download", "NSR-40", "-o", filepath.Join(t.TempDir(), "out")},
		{"work-item", "list", "NSR-40", "--author", "me", "--json", allWorkItem},
		{"work-item", "add", "NSR-40", "--duration", "1h30m", "--type", "Testing", "--text", "contract", "--date", "2026-10-06"},
		{"work-item", "edit", "NSR-40", "115-1", "--duration", "2h", "--type", "Documentation", "--text", "", "--date", "2026-10-05"},
		{"work-item", "delete", "NSR-40", "115-2", "--yes"},
		{"issue", "link", "--list-types", "--json", strings.Join(link.TypeFields, ",")},
		{"issue", "link", "NSR-40", "NSR-41", "--type", "depends on"},
		{"issue", "link", "NSR-40", "--list", "--json", strings.Join(link.LinkFields, ",")},
		{"issue", "unlink", "NSR-40", "NSR-41", "--type", "depends on"},
		{
			"issue", "create", "-p", "NSR", "-s", "contract", "--description", "body", "--assignee", "me", "--tag", "backend",
			"--field", "Priority=Critical", "--field", "Subsystem=Auth,Web", "--field", "Due Date=2026-10-20",
			"--field", "Story points=3", "--field", "Deployed=2026-10-07T10:00:00Z", "--field", "Root cause=cookie",
			"--field", "Estimation=2d", "--field", "Team=QA", "--json", allIssue,
		},
		{"issue", "edit", "NSR-40", "-s", "edited", "-d", "", "--field", "Type=Feature", "--assignee", "jroe", "--add-tag", "regression", "--remove-tag", "sso", "--json", allIssue},
		{"issue", "command", "NSR-40", "State Fixed", "--comment", "done", "--silent"},
		{"issue", "command", "NSR-40", "Priority Critical", "--dry-run"},
		{"issue", "comment", "list", "NSR-40", "--limit", "2", "--json", strings.Join(shared.CommentFields, ",")},
		{"issue", "comment", "edit", "NSR-40", "4-1", "--body", "contract", "--json", strings.Join(commentedit.Fields, ",")},
		{"issue", "comment", "delete", "NSR-40", "4-2", "--yes", "--json", strings.Join(commentdeletion.Fields, ",")},
		{"issue", "comment", "restore", "NSR-40", "4-2", "--json", strings.Join(commentdeletion.Fields, ",")},
		{"issue", "comment", "delete", "NSR-40", "4-2", "--permanent", "--yes"},
		{"issue", "delete", "NSR-41", "--yes"},
		{"tag", "list", "--json", strings.Join(tagshared.Fields, ",")},
		{"tag", "create", "nightly", "--json", strings.Join(tagshared.Fields, ",")},
		{"project", "fields", "NSR", "--json", strings.Join(projectfields.Fields, ",")},
		{"work-item", "report", "--since", "2026-09-01", "--until", "2026-10-31", "--project", "NSR", "--json", strings.Join(workitemreport.Fields, ",")},
		{"issue", "watchers", "NSR-40", "--json", strings.Join(watchers.Fields, ",")},
		{"issue", "vote", "NSR-40", "--json", strings.Join(toggle.VoteFields, ",")},
		{"issue", "unvote", "NSR-40"},
		{"issue", "unwatch", "NSR-40", "--json", strings.Join(toggle.WatchFields, ",")},
		{"issue", "watch", "NSR-40"},
		{"query", "list", "--json", strings.Join(querylist.Fields, ",")},
		{"issue", "activities", "NSR-40", "--json", strings.Join(activities.Fields, ",")},
		{"issue", "count", "project: NSR #Unresolved", "--json", "query,count"},
		{"issue", "list", "-q", "State: ", "--query-assist"},
		{"issue", "command", "NSR-40", "Priority Critical", "--assist", "--json", "commands,suggestions"},
		{"doctor", "--json"},
	}
	for _, args := range runs {
		if code := env.Run(args...); code != 0 {
			t.Fatalf("ytrack %s: exit %d: %s", strings.Join(args, " "), code, env.Stderr)
		}
	}
	// The interactive delete reads the work item before asking.
	env.Interactive()
	env.Stdin.WriteString("y\n")
	if code := env.Run("work-item", "delete", "NSR-40", "115-3"); code != 0 {
		t.Fatalf("interactive delete: exit %d: %s", code, env.Stderr)
	}
	// So do the interactive comment and issue deletes, before asking.
	env.Stdin.WriteString("y\ny\n")
	if code := env.Run("issue", "comment", "delete", "NSR-40", "4-3"); code != 0 {
		t.Fatalf("interactive comment delete: exit %d: %s", code, env.Stderr)
	}
	if code := env.Run("issue", "delete", "NSR-40"); code != 0 {
		t.Fatalf("interactive issue delete: exit %d: %s", code, env.Stderr)
	}

	covered := map[string]bool{}
	written := map[string]bool{}
	for _, r := range yt.Requests() {
		e, ok := c.endpoint(r.Method, r.Path)
		if !ok {
			t.Errorf("%s %s: not in the contract", r.Method, r.Path)
			continue
		}
		covered[e.Method+" "+e.Path] = true
		q, err := url.ParseQuery(r.RawQuery)
		if err != nil {
			t.Errorf("%s %s: bad query: %v", r.Method, r.Path, err)
			continue
		}
		for name := range q {
			if !slices.Contains(e.Query, name) {
				t.Errorf("%s %s: query parameter %q is not in the contract", e.Method, e.Path, name)
			}
		}
		if r.Body != "" && !strings.HasPrefix(r.Header.Get("Content-Type"), "multipart/form-data") {
			for _, p := range c.checkBody(e, r.Body) {
				t.Errorf("%s %s body %s: %s", e.Method, e.Path, r.Body, p)
			}
			attrs, problems := c.checkWrites(e, r.Body)
			for _, a := range attrs {
				written[a] = true
			}
			for _, p := range problems {
				t.Errorf("%s %s body %s: %s", e.Method, e.Path, r.Body, p)
			}
		}
		if fields := q.Get("fields"); fields != "" {
			proj, err := cmdtest.ParseProjection(fields)
			if err != nil {
				t.Errorf("%s %s: %v", e.Method, e.Path, err)
				continue
			}
			for _, p := range c.checkProjection([]string{e.Response}, proj, "") {
				t.Errorf("%s %s fields=%s: %s", e.Method, e.Path, fields, p)
			}
		}
	}
	for _, e := range slices.Concat(c.Endpoints, c.Undocumented, c.Files) {
		if !covered[e.Method+" "+e.Path] {
			t.Errorf("no request exercised %s %s; drop it from the contract or test it", e.Method, e.Path)
		}
	}
	for ty, attrs := range c.Writes {
		for _, a := range attrs {
			if !written[ty+"."+a] {
				t.Errorf("no request body wrote %s.%s; drop it from writes or test it", ty, a)
			}
		}
	}
}

func TestContractWritesAreRecordedAttributes(t *testing.T) {
	c := loadContract(t)
	for ty, attrs := range c.Writes {
		for _, a := range attrs {
			if _, ok := c.Types[ty][a]; !ok {
				t.Errorf("writes lists %s.%s, which types does not", ty, a)
			}
		}
	}
	for ty, attrs := range c.ReadOnlyWrites {
		for a, why := range attrs {
			if !slices.Contains(c.Writes[ty], a) {
				t.Errorf("readOnlyWrites lists %s.%s, which writes does not", ty, a)
			}
			if strings.TrimSpace(why) == "" {
				t.Errorf("readOnlyWrites %s.%s has no evidence", ty, a)
			}
		}
	}
}

func TestContractListsEveryWrittenType(t *testing.T) {
	c := loadContract(t)
	for _, wt := range customfields.WriteTypes() {
		if !slices.Contains(c.Subtypes["IssueCustomField"], wt) {
			t.Errorf("customfields writes %s, which the contract does not list under IssueCustomField", wt)
		}
	}
}

func TestContractCheckerCatchesMistakes(t *testing.T) {
	c := loadContract(t)
	for fields, want := range map[string]string{
		"idReadable,summery":                   "summery is not an attribute of Issue",
		"customFields(name,value(nickname))":   "customFields.value.nickname is not an attribute",
		"summary(name)":                        "summary is not an entity",
		"customFields(name,value(name,login))": "",
	} {
		proj, err := cmdtest.ParseProjection(fields)
		if err != nil {
			t.Fatal(err)
		}
		got := strings.Join(c.checkProjection([]string{"Issue"}, proj, ""), "; ")
		if (want == "") != (got == "") || !strings.Contains(got, want) {
			t.Errorf("fields=%s: problems %q, want %q", fields, got, want)
		}
	}
	if got := c.checkBody(endpoint{Response: "IssueWorkItem"}, `{"duration":{"mins":5},"text":"x"}`); len(got) != 1 || !strings.Contains(got[0], "duration.mins is not an attribute") {
		t.Errorf("a body with an unknown attribute: problems %q", got)
	}
	if got := c.checkBody(endpoint{Response: "Issue"}, `{"customFields":[{"name":"A","$type":"SingleEnumIssueCustomField","value":{"name":"x"}},{"name":"B","value":[{"nick":"y"}]}]}`); len(got) != 1 || !strings.Contains(got[0], "customFields.value.nick is not an attribute") {
		t.Errorf("a body with an unknown attribute in an array: problems %q", got)
	}
	if got := c.checkBody(endpoint{Response: "Issue"}, `{"customFields":[{"name":"A","$type":"HologramIssueCustomField","value":null}]}`); len(got) != 1 || !strings.Contains(got[0], "customFields.$type HologramIssueCustomField is not a listed subtype") {
		t.Errorf("a body with an unlisted $type: problems %q", got)
	}
	if attrs, got := c.checkWrites(endpoint{Response: "IssueAttachment"}, `{"name":"a.png","comment":{"id":"4-1"}}`); len(attrs) != 2 || len(got) != 2 || !strings.Contains(got[0], "writes IssueAttachment.comment, which the contract does not list") {
		t.Errorf("a body writing unlisted attributes: written %q, problems %q", attrs, got)
	}
	if attrs, got := c.checkWrites(endpoint{Response: "Tag", Body: "reference"}, `{"id":"6-3"}`); attrs != nil || got != nil {
		t.Errorf("a reference body: written %q, problems %q", attrs, got)
	}
	if _, ok := c.endpoint("DELETE", "/api/tags"); ok {
		t.Error("an unlisted method matched")
	}
	if e, ok := c.endpoint("GET", "/api/users/me"); !ok || e.Path != "/users/me" {
		t.Errorf("GET /api/users/me matched %v", e)
	}
}
