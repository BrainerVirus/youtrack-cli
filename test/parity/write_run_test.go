package parity

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// lab is two servers that both builds use one after the other, so ports are
// the same in what they print. reset gives them the samples again.
type lab struct {
	a, b *cmdtest.FakeYouTrack

	mu sync.Mutex
	// seen counts A's requests since reset, and answer, when set, may replace
	// the answer to the nth one (from 1).
	seen   int
	answer func(n int, r *http.Request) *reply
}

// reply is an answer the fake does not give by itself.
type reply struct {
	status int
	body   string
}

func newLab(t *testing.T) *lab {
	t.Helper()
	l := &lab{}
	l.a, l.b = twoServers(t)
	next := l.a.Server.Config.Handler
	l.a.Server.Config.Handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		l.mu.Lock()
		l.seen++
		var instead *reply
		if l.answer != nil {
			instead = l.answer(l.seen, r)
		}
		l.mu.Unlock()
		if instead == nil {
			next.ServeHTTP(w, r)
			return
		}
		next.ServeHTTP(httptest.NewRecorder(), r) // records the request
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(instead.status)
		_, _ = io.WriteString(w, instead.body)
	})
	return l
}

func (l *lab) reset(seed func(*lab)) {
	l.mu.Lock()
	l.seen, l.answer = 0, nil
	l.mu.Unlock()
	for _, yt := range []*cmdtest.FakeYouTrack{l.a, l.b} {
		yt.SeedSampleIssues()
		yt.SeedSampleProjects()
		yt.SeedSampleHistory()
		yt.Links, yt.LinkTypes = nil, nil
		yt.Localized, yt.HideFieldSettings, yt.CommandHTML = false, false, false
		yt.IgnoreStarWrites, yt.IgnoreVoteWrites, yt.IgnoreFieldWrites = false, false, nil
		yt.ForbidSilentCommands, yt.ForbidWorkSchedule = false, false
		yt.MinutesADay, yt.DaysAWeek, yt.MaxTop, yt.CommandDescriptions = 0, 0, 0, nil
	}
	if seed != nil {
		seed(l)
	}
}

// oneHost is a login to A alone.
var oneHost = map[string]string{
	"hosts.yml":       "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", user: jdoe, storage: file}\n",
	"credentials.yml": "\"{A}\": \"{TOKEN}\"\n",
}

// bothHosts is a login to A, the default host, and to B, tied to folders
// when paths is set.
func bothHosts(paths string) map[string]string {
	return map[string]string{
		"hosts.yml": "default_host: \"{A}\"\nhosts:\n  \"{A}\": {url: \"http://{A}\", user: jdoe, storage: file}\n" +
			"  \"{B}\": {url: \"http://{B}\", user: jdoe, storage: file, paths: [" + paths + "]}\n",
		"credentials.yml": "\"{A}\": \"{TOKEN}\"\n\"{B}\": perm-d29yaw==.d29yaw==.w0rkT0k3nValue\n",
	}
}

// home is a new home directory with these config files.
func (l *lab) home(t *testing.T, files map[string]string) authEnv {
	t.Helper()
	e := newAuthEnv(t, l.a, l.b, "unix:path=/nonexistent/bus")
	if err := os.MkdirAll(e.config(), 0o700); err != nil {
		t.Fatal(err)
	}
	for name, text := range files {
		if err := os.WriteFile(filepath.Join(e.config(), name), []byte(e.fill(text)), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return e
}

// both runs one command with both builds, each on fresh samples and in a
// home of its own, compares them and returns what the Go build did.
func (l *lab) both(t *testing.T, b twoBuilds, files map[string]string, seed func(*lab), s step) outcome {
	t.Helper()
	run := func(bin string) outcome {
		l.reset(seed)
		return l.home(t, files).run(t, bin, s)
	}
	want, got := run(b.golang), run(b.rust)
	if s.looseErr {
		want.stderr, got.stderr = "", ""
	}
	compare(t, got, want)
	return want
}

// words splits a command line at spaces; _ in a word stands for a space.
func words(line string) step {
	args := strings.Fields(line)
	for i := range args {
		args[i] = strings.ReplaceAll(args[i], "_", " ")
	}
	return step{args: args}
}

// addField adds a custom field to NSR on A.
func addField(l *lab, id, name, fieldType, issueType, bundle string) {
	var def map[string]any
	wire := fmt.Sprintf(`{"$type": "ProjectCustomField", "id": %q, "canBeEmpty": true, "issueType": %q,
		"field": {"$type": "CustomField", "name": %q, "fieldType": {"$type": "FieldType", "id": %q}}, "bundle": %s}`, id, issueType, name, fieldType, bundle)
	if err := json.Unmarshal([]byte(wire), &def); err != nil {
		panic(err)
	}
	l.a.ProjectFields["0-12"] = append(l.a.ProjectFields["0-12"], def)
}

// bundleOf is a bundle of these values; a leading ! archives one.
func bundleOf(values ...string) string {
	all := make([]map[string]any, len(values))
	for i, v := range values {
		name, old := strings.CutPrefix(v, "!")
		all[i] = map[string]any{"$type": "VersionBundleElement", "name": name, "archived": old}
	}
	b, _ := json.Marshal(map[string]any{"values": all})
	return string(b)
}

func moreFields(l *lab) {
	addField(l, "93-30", "Iteration", "version[*]", "MultiVersionIssueCustomField", bundleOf("Nov 16 – 29, 2026", "Nov 30 – Dec 13, 2026", "Backlog", "!Old sprint, 2025"))
	addField(l, "93-31", "Release", "version[1]", "SingleVersionIssueCustomField", bundleOf("2.1.5", "2.1 – 2.2", "3.0, 2026"))
	addField(l, "93-32", "Quarters", "enum[*]", "MultiEnumIssueCustomField", bundleOf("Q3", "2026", "Q3, 2026"))
	addField(l, "93-33", "Cost", "float", "SimpleIssueCustomField", "null")
	addField(l, "93-34", "Note", "string", "SimpleIssueCustomField", "null")
	addField(l, "93-35", "Built in", "build[1]", "SingleBuildIssueCustomField", bundleOf())
	addField(l, "93-36", "Mood", "hologram[1]", "HologramIssueCustomField", "null")
	addField(l, "93-37", "Stages", "state[*]", "StateIssueCustomField", bundleOf("Open"))
	addField(l, "93-38", "Teams", "group[*]", "MultiGroupIssueCustomField", `{"groups": [{"name": "Developers"}, {"name": "QA"}]}`)
	addField(l, "93-39", "Owners", "group[1]", "SingleGroupIssueCustomField", "null")
	addField(l, "93-40", "Fix-version", "string", "SimpleIssueCustomField", "null")
	addField(l, "93-41", "Many", "enum[1]", "SingleEnumIssueCustomField", bundleOf(strings.Fields("a1 a2 a3 a4 a5 a6 a7 a8 a9 b1 b2 b3 b4 b5 b6 b7 b8 b9 c1 c2 c3 c4 c5")...))
	addField(l, "93-42", "Reviewers", "user[*]", "MultiUserIssueCustomField", `{"aggregatedUsers": [
		{"login": "jdoe", "fullName": "John Doe", "email": "john.doe@example.com"}, {"login": "jroe", "fullName": "Jane Roe", "email": "jane@example.com"},
		{"login": "akim", "fullName": "Alex Kim"}, {"login": "akim2", "fullName": "Alex  Kim"},
		{"login": "dzed", "fullName": "Doe, Zed"}, {"login": "doe", "fullName": "Dana Doe"}, {"login": "zed", "fullName": "Zed Zee"}, {"login": "pal", "fullName": "Pal, Ann"}]}`)
}

func localized(l *lab) { l.a.Localized = true }
func hidden(l *lab)    { l.a.HideFieldSettings = true }

func linked(l *lab) {
	l.a.Links = []cmdtest.Link{{TypeID: "173-1", Source: "NSR-41", Target: "NSR-40"}, {TypeID: "173-0", Source: "NSR-41", Target: "NSR-40"}}
}

// ignoreCommands makes A accept every command without applying it.
func ignoreCommands(l *lab) {
	l.answer = func(_ int, r *http.Request) *reply {
		if !strings.HasSuffix(r.URL.Path, "/api/commands") {
			return nil
		}
		return &reply{200, `{"commands":[]}`}
	}
}

// writeScenes are commands that need a server other than the samples, or
// that print its address. Each line is a command, with _ for a space inside
// a word.
var writeScenes = []struct {
	name  string
	seed  func(*lab)
	lines string
}{
	{"samples", nil, `
issue edit NSR-999 -s x
issue edit NSR-999 -f Type=Bug
issue edit NSR-999 --add-tag sso
issue edit {A}/issue/NSR-40/a-slug -s x
issue edit http://{A}/issue/NSR-40?x=1#y -s x
issue edit https://elsewhere.example/issue/NSR-40 -s x
issue command NSR-40 NSR-99 State_Open
issue command 2-4040 OPS-1 State_Open
issue command http://{A}/issue/NSR-40 NSR-41 State_Open
issue command https://elsewhere.example/issue/NSR-40 State_Open --dry-run
issue delete NSR-99 --yes
issue delete https://elsewhere.example/issue/NSR-40 --yes
issue delete http://{A}/issue/NSR-40 --yes
issue link NSR-99
issue link http://{A}/issue/NSR-40
issue link https://elsewhere.example/issue/NSR-40
issue link NSR-40 NSR-99 --type depends_on
issue link NSR-40 NSR-41 NSR-99 --type depends_on
issue link NSR-99 NSR-40 --type depends_on
issue link NSR-40 http://{A}/issue/NSR-41 --type relates
issue link NSR-40 https://elsewhere.example/issue/NSR-41 --type relates
issue unlink NSR-99 NSR-41 --type relates
issue vote NSR-99
issue vote https://elsewhere.example/issue/NSR-40
issue unwatch NSR-99
issue vote NSR-40 --host ftp://x
issue vote NSR-40 --host nope.example
`},
	{"more field types", moreFields, `
issue create -p NSR -s x -f Iteration=Nov_30_–_Dec_13
issue create -p NSR -s x -f Iteration=nov_30_-_dec_13,_2026,backlog
issue create -p NSR -s x -f Iteration=Backlog,Nov_30_–_Dec_13\,_2026
issue create -p NSR -s x -f Iteration=Nov
issue create -p NSR -s x -f Iteration=Nov_3
issue create -p NSR -s x -f Iteration=Old_sprint,_2025
issue create -p NSR -s x -f Iteration=
issue create -p NSR -s x -f Release=2.1
issue create -p NSR -s x -f Release=3.0
issue create -p NSR -s x -f Quarters=Q3,2026
issue create -p NSR -s x -f Quarters=Q3,_2026
issue create -p NSR -s x -f Cost=2.50
issue create -p NSR -s x -f Cost=1e-7
issue create -p NSR -s x -f Cost=1e21
issue create -p NSR -s x -f Cost=1e400
issue create -p NSR -s x -f Cost=nan
issue edit NSR-40 -f Cost=-inf
issue create -p NSR -s x -f Cost=much
issue create -p NSR -s x -f Note=42
issue create -p NSR -s x -f Note=
issue create -p NSR -s x -f Built_in=1.0
issue create -p NSR -s x -f Mood=happy
issue create -p NSR -s x -f Stages=Open
issue create -p NSR -s x -f Teams=qa,developers
issue create -p NSR -s x -f Teams=
issue create -p NSR -s x -f Owners=QA
issue create -p NSR -s x -f fix_version=2026.3
issue create -p NSR -s x -f Many=zz
issue create -p NSR -s x -f Many=a
issue create -p NSR -s x -f Reviewers=jane_roe,JOHN.DOE@example.com
issue create -p NSR -s x -f Reviewer=me,akim
issue create -p NSR -s x -f Reviewers=Alex_Kim
issue create -p NSR -s x -f Reviewers=Doe,_Zed
issue create -p NSR -s x -f Reviewers=Doe,Zed
issue create -p NSR -s x -f Reviewers=doe,zed
issue create -p NSR -s x -f Reviewers=Pal,Ann,jroe
issue create -p NSR -s x -f Reviewers=Doe\,_Zed
issue create -p NSR -s x -f Reviewers=Roe
issue create -p NSR -s x -f Reviewers=jroe -f reviewer=jdoe
issue create -p NSR -s x -f Reviewers=jroe -f Assignee=jdoe -f Reviewer=x
issue create -p NSR -s x -f Reviewers=jroe --json customFields
issue command NSR-40 Reviewer_jroe
issue command NSR-40 Reviewer_jroe --dry-run
project fields NSR
project fields NSR --json name,type,bundle,required,default
`},
	{"an account that cannot read the settings", hidden, `
issue create -p NSR -s x -f Type=Task
issue create -p NSR -s x -a jroe
issue create -p NSR -s x -a nobody
issue edit NSR-40 -f Type=Task
issue edit NSR-40 -a jroe
issue edit NSR-40 -f Severity=High
project fields NSR
project fields NSR --json name,type,default
project fields OPS
`},
	{"no source for the fields", func(l *lab) { hidden(l); l.a.Issues = nil }, `
issue create -p NSR -s x -f Type=Task
project fields NSR
`},
	{"fields of another project with that name", func(l *lab) { hidden(l); l.a.AddProject("Nightshift") }, `
issue create -p Nightshift -s x -f Type=Task
`},
	{"issues that show no fields", func(l *lab) { hidden(l); l.a.ProjectFields["0-12"] = nil }, `
issue edit NSR-40 -f Type=Task
issue command NSR-40 Typo_x
`},
	{"projects with alike names", func(l *lab) {
		for i, p := range [][2]string{{"XYZ", "NSR"}, {"nsr2", "Shared"}, {"SHR", "shared"}, {"aBc", "x"}, {"AbC", "y"}} {
			l.a.Projects = append(l.a.Projects, map[string]any{"$type": "Project", "id": fmt.Sprintf("0-2%d", i), "shortName": p[0], "name": p[1], "archived": false})
		}
	}, `
issue create -p NSR -s x
issue create -p xyz -s x
issue create -p SHARED -s x
issue create -p abc -s x
issue create -p AbC -s x
`},
	{"pages of one", func(l *lab) { l.a.MaxTop = 1 }, `
issue create -p OPS -s x --tag regression
issue create -p NSR -s x -f Type=Task
issue link --list-types
project fields NSR --json name
`},
	{"field writes that do not take", func(l *lab) { l.a.IgnoreFieldWrites = []string{"Type", "Subsystem", "Assignee"} }, `
issue create -p NSR -s x -f Type=Task -f Priority=Minor -a jroe
issue edit NSR-40 -f Type=Task -f Priority=Minor
issue edit NSR-40 -f Type=bug
issue edit NSR-40 -f Subsystem=Web,Auth
issue edit NSR-40 -f Subsystem=Web
issue edit NSR-40 -a jdoe
issue edit NSR-40 -a jroe --json assignee
`},
	{"commands that do not take", ignoreCommands, `
issue create -p NSR -s x -f Estimation=1w_2d
issue edit NSR-40 -f Estimation=2d -f Type=Task
issue edit NSR-40 -f Estimation=12h30m
issue command NSR-40 State_Fixed --json commands
issue command NSR-40 State_Fixed
`},
	{"another work schedule", func(l *lab) { ignoreCommands(l); l.a.MinutesADay, l.a.DaysAWeek = 360, 4 }, `
issue edit NSR-40 -f Estimation=12h30m
issue edit NSR-40 -f Estimation=2d30m
issue edit NSR-40 -f Estimation=1d4h30m
`},
	{"a work schedule nobody may read", func(l *lab) { ignoreCommands(l); l.a.ForbidWorkSchedule = true }, `
issue edit NSR-40 -f Estimation=1w
issue edit NSR-40 -f Estimation=1d4h30m
issue edit NSR-40 -f Estimation=2d
`},
	{"a Spanish instance", localized, `
issue edit NSR-40 -f Estado=Solucionado -f prioridad=crítico
issue edit NSR-40 -f Estado=Nada
issue create -p NSR -s x -f Prioridad=Obstaculizador
issue command NSR-40 State_Fixed_for_jroe
issue command NSR-40 in_OPS
issue command NSR-40 for_me --dry-run --json command,commands
issue command NSR-40 for_me --assist
issue command NSR-40 State_Bogus_for_me
issue command NSR-40 State_In_Progress_for_me
issue command NSR-40 State_En_curso_for_me
issue command NSR-40 State_In_Progress_in_OPS --dry-run
issue command NSR-40 State_In_Progress_for_me --dry-run
issue command NSR-40 for_jroe_in_OPS_for_jdoe_in_NSR_for_me
issue command NSR-40 State_Bogus_for_jroe_in_OPS_for_jdoe_in_NSR_for_me --dry-run
issue command NSR-40 comment_for_me --comment for_me_in_OPS
issue command NSR-40 tag_{for_me}
issue command NSR-40 for
issue link NSR-40 NSR-41 --type Depende_de
issue link NSR-40 NSR-41 --type Dependencia
issue link NSR-40 NSR-41 --type relaciones
issue link NSR-40 NSR-99 --type depende_de
issue vote NSR-40
issue vote NSR-41
project fields NSR
`},
	{"a localized name that is another's own", func(l *lab) {
		localized(l)
		addField(l, "93-50", "Estado", "string", "SimpleIssueCustomField", "null")
		l.a.LinkTypes = []map[string]any{
			{"$type": "IssueLinkType", "id": "173-1", "name": "Depend", "directed": true, "sourceToTarget": "is required for", "targetToSource": "depends on"},
			{"$type": "IssueLinkType", "id": "173-7", "name": "Blocks", "directed": true, "sourceToTarget": "blocks", "targetToSource": "depende de"},
		}
	}, `
issue edit NSR-40 -f Estado=Open
issue link NSR-40 NSR-41 --type depende_de
issue link NSR-40 NSR-41 --type blocks
`},
	{"links", linked, `
issue link NSR-40
issue link NSR-41 --list
issue link list NSR-41 --json phrase
issue link NSR-40 --json issue,type,phrase,direction,issues
issue unlink NSR-40 NSR-41 --type depends_on
issue unlink NSR-40 2-4041 --type depends_on --json issue,type,phrase,direction,issues
issue unlink NSR-40 nsr-41 --type depends_on
issue unlink NSR-40 NSR-41 --type is_required_for
issue unlink NSR-40 NSR-41 NSR-99 --type depends_on
issue unlink NSR-40 NSR-41 --type Relates
`},
	{"no link types", func(l *lab) { l.a.LinkTypes = []map[string]any{} }, `
issue link --list-types
issue link --list-types --json name
issue link NSR-40
issue link NSR-40 NSR-41 --type relates
`},
	{"descriptions in HTML", func(l *lab) {
		l.a.CommandHTML = true
		l.a.Tags = append(l.a.Tags, map[string]any{"$type": "Tag", "id": "6-9", "name": "R&D"})
	}, `
issue command NSR-40 tag_R&D_for_me --dry-run
issue command NSR-40 tag_R&D_for_me --dry-run --json commands
issue command NSR-40 tag_R&D --assist
`},
	{"hostile descriptions", func(l *lab) {
		l.a.CommandDescriptions = []string{"a < b > c &eacute;&#27;[31m\n&nbsp;x", `Set <i>x</i> &lt;b&gt; 1<2 &#x41;&copy2`}
	}, `
issue command NSR-40 State_Fixed_for_me --dry-run
issue command NSR-40 State_Fixed_for_me --dry-run --json commands
`},
	{"silent commands that are not allowed", func(l *lab) { l.a.ForbidSilentCommands = true }, `
issue command NSR-40 Type_Task --silent
issue command NSR-40 NSR-41 Type_Task --silent --comment it's_done
issue command NSR-40 OPS-1 Type_Task --silent
issue command 2-4040 Type_Task --silent
issue command http://{A}/issue/NSR-40?a=b Type_Task --silent --host {A}
`},
	{"votes and stars that do not take", func(l *lab) { l.a.IgnoreVoteWrites, l.a.IgnoreStarWrites = true, true }, `
issue vote NSR-40
issue unvote NSR-40
issue watch NSR-41
issue watch NSR-40
issue unwatch NSR-40
`},
}

// TestParityWriteScenes runs writeScenes.
func TestParityWriteScenes(t *testing.T) {
	t.Parallel()
	b := builds(t)
	for _, scene := range writeScenes {
		t.Run(scene.name, func(t *testing.T) {
			t.Parallel()
			l := newLab(t)
			for _, line := range lines(scene.lines) {
				t.Run(line, func(t *testing.T) { l.both(t, b, oneHost, scene.seed, words(line)) })
			}
		})
	}
}

// TestParityWriteFaults breaks each request of each command in turn, in
// every way a server or a proxy can.
func TestParityWriteFaults(t *testing.T) {
	t.Parallel()
	b := builds(t)
	faults := map[string]reply{
		"400":       {400, `{"error":"bad_request","error_description":"No <way>"}`},
		"401":       {401, `{"error":"Unauthorized","error_description":"You are not logged in."}`},
		"403":       {403, `{"error":"Forbidden"}`},
		"404":       {404, `{"error":"Not Found","error_description":"Entity not found"}`},
		"500":       {500, "<html>oops</html>"},
		"html":      {200, "<html>"},
		"cut":       {200, `[{"id":"1"`},
		"cut too":   {200, `{"id":`},
		"nothing":   {200, ""},
		"a list":    {200, "[]"},
		"an object": {200, "{}"},
		"null":      {200, "null"},
		"text":      {200, `"x"`},
		"more":      {200, `{} trailing`},
	}
	for _, c := range []struct {
		line string
		seed func(*lab)
	}{
		{"issue create -p NSR -s x -d y -f Estimation=3h -a jroe --tag sso --json customFields", nil},
		{"issue create -p NSR -s x -f Assignee=me", nil},
		{"issue create -p NSR -s x -f Type=Bug", hidden},
		{"issue edit NSR-40 -s x -f Estimation=1d -f Type=Task --add-tag regression --remove-tag sso", nil},
		{"issue edit NSR-40 -a jroe", hidden},
		{"issue command NSR-40 State_Fixed", nil},
		{"issue command NSR-40 State_Fixed --silent", nil},
		{"issue command NSR-40 Stat_Fixed", nil},
		{"issue command NSR-40 State_Fixed_for_me", localized},
		{"issue command NSR-40 State_Fixed_for_me --dry-run", localized},
		{"issue command NSR-40 for_me --assist", localized},
		{"issue delete NSR-40 --yes", nil},
		{"issue link NSR-40 NSR-41 --type relates", nil},
		{"issue link NSR-40 NSR-99 --type relates", nil},
		{"issue link NSR-40", linked},
		{"issue link --list-types", nil},
		{"issue unlink NSR-40 NSR-41 --type relates", linked},
		{"issue vote NSR-40", nil},
		{"issue vote NSR-41", nil},
		{"issue watch NSR-41", nil},
		{"project fields NSR", nil},
		{"project fields NSR --json name", hidden},
	} {
		t.Run(c.line, func(t *testing.T) {
			t.Parallel()
			l := newLab(t)
			sent := len(l.both(t, b, oneHost, c.seed, words(c.line)).requests)
			for n := 1; n <= sent; n++ {
				for name, fault := range faults {
					t.Run(fmt.Sprintf("%s at %d", name, n), func(t *testing.T) {
						l.both(t, b, oneHost, func(l *lab) {
							if c.seed != nil {
								c.seed(l)
							}
							l.answer = func(at int, _ *http.Request) *reply {
								if at == n {
									return &fault
								}
								return nil
							}
						}, words(c.line))
					})
				}
			}
		})
	}
}

// TestParityWriteHosts checks which host a write goes to.
func TestParityWriteHosts(t *testing.T) {
	t.Parallel()
	b := builds(t)
	// Only B has NSR.
	onB := func(l *lab) {
		l.a.Issues = nil
		l.a.Projects = l.a.Projects[1:]
	}
	nowhere := func(l *lab) { onB(l); l.b.Projects, l.b.Issues = nil, nil }
	commands := lines(`
issue edit NSR-40 -s x
issue edit NSR-40 -f Type=Task
issue edit 2-4040 -s x
issue command NSR-40 NSR-41 State_Fixed
issue command NSR-40 OPS-1 State_Fixed
issue command NSR-40 State_Bogus --dry-run
issue delete NSR-40 --yes
issue link NSR-40 NSR-41 --type relates
issue link NSR-40
issue unlink NSR-40 NSR-41 --type relates
issue vote NSR-40
issue vote NSR-41
issue watch NSR-41
issue edit NSR-40 -s x --host http://{A}
issue edit http://{B}/issue/NSR-40 -s x
issue edit http://{B}/issue/NSR-40 -s x --host {A}
issue command NSR-41 http://{B}/issue/NSR-40 State_Fixed
issue command http://{A}/issue/NSR-41 http://{B}/issue/NSR-40 State_Fixed
issue link NSR-41 http://{B}/issue/NSR-40 --type relates
issue link http://{A}/issue/NSR-41 http://{B}/issue/NSR-40 --type relates
issue delete http://{B}/issue/NSR-40 --yes
issue vote https://elsewhere.example/issue/NSR-40
issue create -p NSR -s x
project fields NSR
`)
	for _, c := range []struct {
		name  string
		files map[string]string
		seed  func(*lab)
		env   []string
		dir   string
	}{
		{"the default host has the issue", bothHosts(""), nil, nil, ""},
		{"only the other host has it", bothHosts(""), onB, nil, ""},
		{"no host has it", bothHosts(""), nowhere, nil, ""},
		{"a folder rule picks the other host", bothHosts("~/work/**"), nil, nil, "work"},
		{"the other host is for other folders", bothHosts("~/work/**"), onB, nil, ""},
		{"a host in the environment", bothHosts(""), onB, []string{"YTRACK_HOST={A}"}, ""},
		{"a token in the environment", bothHosts(""), onB, []string{"YTRACK_TOKEN={TOKEN}"}, ""},
		{"no login", nil, nil, nil, ""},
		{"a token and no host", nil, nil, []string{"YTRACK_TOKEN={TOKEN}"}, ""},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			l := newLab(t)
			for _, line := range commands {
				t.Run(line, func(t *testing.T) { l.both(t, b, c.files, c.seed, words(line).with(c.env...).in(c.dir)) })
			}
		})
	}
}

// TestParityWriteInput covers what comes from standard input, a file, the
// configuration and the color settings.
func TestParityWriteInput(t *testing.T) {
	t.Parallel()
	b := builds(t)
	l := newLab(t)
	with := func(name, text string) map[string]string {
		files := map[string]string{name: text}
		for k, v := range oneHost {
			files[k] = v
		}
		return files
	}
	mars := with("config.yml", "timezone: Mars/Base\n")
	for _, c := range []struct {
		name  string
		files map[string]string
		step  step
	}{
		{"a description on standard input", oneHost, words("issue create -p NSR -s x -F -").reading("one\r\ntwo\n\n")},
		{"standard input with controls", oneHost, words("issue edit NSR-40 -F -").reading("a\x00\x7f\u2028<b>\\")},
		{"a description file", with("notes.md", "# Notes\n"), words("issue create -p NSR -s x -F ../config/notes.md").in("work")},
		{"a zone in config.yml", with("config.yml", "timezone: America/Santiago\n"), words("issue create -p NSR -s x -f Deployed=2026-04-04T23:30")},
		{"a zone in TZ", oneHost, words("issue create -p NSR -s x -f Deployed=2026-03-29T02:30").with("TZ=Europe/Berlin")},
		{"an unknown zone", mars, words("issue create -p NSR -s x -f Type=Bug")},
		{"an unknown zone and no fields", mars, words("issue create -p NSR -s x")},
		{"an unknown zone in an edit", mars, words("issue edit NSR-40 -s x")},
		{"an unknown zone in an edit of a field", mars, words("issue edit NSR-40 -f Type=Bug")},
		{"a trace", oneHost, words("issue vote NSR-40 --debug").anyStderr()},
	} {
		t.Run(c.name, func(t *testing.T) { l.both(t, b, c.files, nil, c.step) })
	}
	for _, line := range lines(`
issue create -p NSR -s x --json idReadable,tags,resolved
issue create -p NSR -s x -f Type=Bugg
issue edit NSR-40 -s x --json summary --jq .
issue command NSR-40 State_Fixed --json issue,dryRun,commands
issue command NSR-40 State_Bogus
issue link NSR-40 NSR-41 --type relates
issue link NSR-40 --json phrase,issues
issue link --list-types
issue unlink NSR-40 NSR-41 --type relates
issue vote NSR-40 --json votes,voted
project fields NSR
project fields NSR --json name,default
project fields NSR --json name --template {{range_.}}{{tablerow_.name}}{{end}}
`) {
		t.Run("colors/"+line, func(t *testing.T) {
			l.both(t, b, oneHost, linked, words(line).with("CLICOLOR_FORCE=1"))
		})
	}
}

// exchange is a question to wait for and what to type then.
type exchange struct{ wait, answer string }

// onTerminal runs a command on a pseudo-terminal of some width and answers
// each question once it is asked, so what the terminal shows is always in the
// same order.
func (e authEnv) onTerminal(t *testing.T, bin string, columns int, command, editor string, talk []exchange) outcome {
	t.Helper()
	sent := len(e.a.Requests())
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	line := fmt.Sprintf("stty rows 24 cols %d; '%s' %s", columns, bin, e.fill(command))
	cmd := exec.CommandContext(ctx, "script", "-qec", line, os.DevNull)
	cmd.Dir = e.home
	cmd.Env = []string{
		"HOME=" + e.home, "PATH=" + os.Getenv("PATH"), "TERM=xterm", "SHELL=/bin/sh", "TZ=UTC", "EDITOR=" + editor,
		"DBUS_SESSION_BUS_ADDRESS=" + e.bus, "XDG_RUNTIME_DIR=" + e.home,
		"YTRACK_CONFIG_DIR=" + e.config(), "YTRACK_CACHE_DIR=" + filepath.Join(e.home, "cache"), "YTRACK_NO_UPDATE_NOTIFIER=1",
	}
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	var shown strings.Builder
	from, buf := 0, make([]byte, 4096)
	for {
		n, err := stdout.Read(buf)
		shown.Write(buf[:n])
		if len(talk) > 0 {
			if at := strings.Index(shown.String()[from:], talk[0].wait); at >= 0 {
				from += at + len(talk[0].wait)
				_, _ = io.WriteString(stdin, talk[0].answer)
				talk = talk[1:]
			}
		}
		if err != nil {
			break
		}
	}
	err = cmd.Wait()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	if len(talk) > 0 {
		t.Errorf("%s never asked %q:\n%s", bin, talk[0].wait, shown.String())
	}
	o := outcome{stdout: strings.ReplaceAll(shown.String(), e.home, "HOME"), code: cmd.ProcessState.ExitCode()}
	for _, r := range e.a.Requests()[sent:] {
		o.requests = append(o.requests, fmt.Sprintf("%s %s?%s %s", r.Method, r.Path, r.RawQuery, r.Body))
	}
	// What the editor was given.
	if seen, err := os.ReadFile(filepath.Join(e.home, "seen")); err == nil {
		o.requests = append(o.requests, "editor: "+string(seen))
	}
	return o
}

// TestParityWriteTerminal compares what a terminal shows: questions,
// confirmations, colors and tables.
func TestParityWriteTerminal(t *testing.T) {
	t.Parallel()
	b := builds(t)
	if _, err := exec.LookPath("script"); err != nil || runtime.GOOS != "linux" {
		t.Skip("needs util-linux's script")
	}
	l := newLab(t)
	const (
		editor   = `sh -c 'cp "$0" ~/seen; printf "From <editor>  \n\n" > "$0"'`
		project  = "? Project: "
		summary  = "? Summary: "
		describe = "? Write a description in your editor? (y/N) "
		remove   = "This cannot be undone. (y/N) "
	)
	long := func(l *lab) { l.a.Issues[0]["summary"] = strings.Repeat("Größe \"x\"\n\x1b[31m ", 9) }
	for _, c := range []struct {
		name, command, editor string
		seed                  func(*lab)
		talk                  []exchange
		code                  int
	}{
		{"create asks for all", "issue create", editor, nil, []exchange{{project, "\n"}, {project, " nsr \n"}, {summary, "  \n"}, {summary, "Typed é\n"}, {describe, "y\n"}}, 0},
		{"create without a description", "issue create -p NSR", "", nil, []exchange{{summary, "x\n"}, {describe, "maybe\n"}, {describe, "\n"}}, 0},
		{"create with all but the question", "issue create -p NSR -s x", "", nil, []exchange{{describe, "n\n"}}, 0},
		{"create cancelled at the project", "issue create", "", nil, []exchange{{project, "\x04"}}, 2},
		{"create cancelled at the description", "issue create -p NSR -s x", "", nil, []exchange{{describe, "\x04"}}, 2},
		{"create with an editor", "issue create -p NSR -s x --editor", editor, nil, nil, 0},
		{"create with an editor that fails", "issue create -p NSR -s x --editor", "false", nil, nil, 1},
		{"create as JSON", "issue create -p NSR -s x -d y --json idReadable,tags,url", "", nil, nil, 0},
		{"create for an unknown project", "issue create -p NOPE -s x", "", nil, []exchange{{describe, "n\n"}}, 1},
		{"edit with an editor", "issue edit NSR-40 --editor -f Type=Task --add-tag regression", editor, nil, nil, 0},
		{"edit says what changed", "issue edit NSR-40 -s 'New title' -d x -f Estimation=1d -f Type=Task --add-tag regression --remove-tag sso", "", nil, nil, 0},
		{"delete on yes", "issue delete 2-4041", "", nil, []exchange{{remove, "YES\n"}}, 0},
		{"delete on no", "issue delete NSR-40", "", nil, []exchange{{remove, "n\n"}}, 2},
		{"delete without an answer", "issue delete NSR-40", "", nil, []exchange{{remove, "\x04"}}, 2},
		{"delete with a long summary", "issue delete NSR-40", "", long, []exchange{{remove, "\n"}}, 2},
		{"delete of nothing", "issue delete NSR-99", "", nil, nil, 1},
		{"delete without asking", "issue delete NSR-40 --yes", "", nil, nil, 0},
		{"a command", "issue command NSR-40 NSR-41 'State Fixed for me'", "", nil, nil, 0},
		{"a command that is only tried", "issue command NSR-40 'State Fixed' --dry-run", "", nil, nil, 0},
		{"a command tried as JSON", "issue command NSR-40 'State Fixed' --dry-run --json commands", "", nil, nil, 0},
		{"a rejected command", "issue command NSR-40 'State Bogus'", "", nil, nil, 1},
		{"a link", "issue link NSR-40 NSR-41 --type relates", "", nil, nil, 0},
		{"links", "issue link NSR-40", "", linked, nil, 0},
		{"link types", "issue link --list-types", "", nil, nil, 0},
		{"unlink", "issue unlink NSR-40 NSR-41 --type relates", "", linked, nil, 0},
		{"vote", "issue vote NSR-40", "", nil, nil, 0},
		{"unvote after no vote", "issue unvote NSR-40", "", nil, nil, 0},
		{"watch", "issue watch NSR-41", "", nil, nil, 0},
		{"unwatch", "issue unwatch NSR-40", "", nil, nil, 0},
		{"fields", "project fields NSR", "", moreFields, nil, 0},
		{"fields without color", "project fields NSR --no-color", "", hidden, nil, 0},
	} {
		for _, columns := range []int{40, 200} {
			t.Run(fmt.Sprintf("%s/%d columns", c.name, columns), func(t *testing.T) {
				run := func(bin string) outcome {
					l.reset(c.seed)
					return l.home(t, oneHost).onTerminal(t, bin, columns, c.command, c.editor, slices.Clone(c.talk))
				}
				want := run(b.golang)
				if want.code != c.code {
					t.Fatalf("the Go build exits %d, want %d:\n%s", want.code, c.code, want.stdout)
				}
				compare(t, run(b.rust), want)
			})
		}
	}
}
