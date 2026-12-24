package issue_test

import (
	"net/http"
	"strings"
	"testing"
)

func TestFieldLocalizedNames(t *testing.T) {
	t.Run("on a Spanish instance, the field and value as the UI shows them write the canonical names, with notes", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "edit", "NSR-40", "--field", "Estado=Solucionado", "--field", "prioridad=crítico")
		if got := storedField(t, yt, "NSR-40", "State"); got.(map[string]any)["name"] != "Fixed" {
			t.Errorf("State = %v", got)
		}
		if got := storedField(t, yt, "NSR-40", "Priority"); got.(map[string]any)["name"] != "Critical" {
			t.Errorf("Priority = %v", got)
		}
		if n := len(requests(yt, http.MethodPost, "/api/commands")); n != 0 {
			t.Errorf("sent %d commands", n)
		}
		for _, want := range []string{
			`note: using field "State" for "Estado" (its name in the instance's language)`,
			`note: using "Fixed" for "Solucionado" in field "State" (its name in the instance's language)`,
			`note: using field "Priority" for "prioridad"`,
		} {
			if !strings.Contains(env.Stderr.String(), want) {
				t.Errorf("stderr lacks %q:\n%s", want, env.Stderr)
			}
		}
	})

	t.Run("on an English instance, a Spanish field name is still unknown", func(t *testing.T) {
		env, _ := writable(t)
		if code := env.Run("issue", "edit", "NSR-40", "--field", "Estado=Fixed"); code != 1 || !strings.Contains(env.Stderr.String(), `no custom field "Estado"`) {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
	})

	t.Run("given a localized name that is also another field's own name, it refuses and writes nothing", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		addNSRField(t, yt, `{"$type": "SimpleProjectCustomField", "id": "93-40", "canBeEmpty": true, "issueType": "SimpleIssueCustomField",
		 "field": {"$type": "CustomField", "id": "58-40", "name": "Estado", "fieldType": {"$type": "FieldType", "id": "string"}}}`)
		if code := env.Run("issue", "edit", "NSR-40", "--field", "Estado=Open"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `"Estado" names more than one field: "State" (shown as "Estado") and "Estado"`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr lacks %q:\n%s", want, env.Stderr)
		}
		if n := len(requests(yt, http.MethodPost, "/api/issues/NSR-40")); n != 0 {
			t.Errorf("wrote %d times", n)
		}
	})
}

func TestLinkLocalizedPhrases(t *testing.T) {
	t.Run("on a Spanish instance, the UI's phrase links through the same end as the English one, with a note", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		mustRun(t, env, "issue", "link", "NSR-40", "NSR-41", "--type", "Depende de")
		if w := linkWrites(yt); len(w) != 1 || w[0].Path != "/api/issues/NSR-40/links/173-1t/issues" {
			t.Errorf("writes = %+v", w)
		}
		if want := `note: using link phrase "depends on" for "Depende de"`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr lacks %q:\n%s", want, env.Stderr)
		}
	})

	t.Run("on a Spanish instance, a directed type's UI name is refused like its English name", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		if code := env.Run("issue", "link", "NSR-40", "NSR-41", "--type", "Dependencia"); code != 1 || !strings.Contains(env.Stderr.String(), "is a directed link type") {
			t.Errorf("exit %d: %s", code, env.Stderr)
		}
		if w := linkWrites(yt); len(w) != 0 {
			t.Errorf("writes = %+v", w)
		}
	})

	t.Run("given a localized phrase that is another type's own phrase, it refuses naming both", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		yt.LinkTypes = []map[string]any{
			{"$type": "IssueLinkType", "id": "173-1", "name": "Depend", "directed": true, "sourceToTarget": "is required for", "targetToSource": "depends on"},
			{"$type": "IssueLinkType", "id": "173-7", "name": "Blocks", "directed": true, "sourceToTarget": "blocks", "targetToSource": "depende de"},
		}
		if code := env.Run("issue", "link", "NSR-40", "NSR-41", "--type", "depende de"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		for _, want := range []string{`"depends on" (shown as "depende de")`, `"depende de"`, "does not guess"} {
			if !strings.Contains(env.Stderr.String(), want) {
				t.Errorf("stderr lacks %q:\n%s", want, env.Stderr)
			}
		}
		if w := linkWrites(yt); len(w) != 0 {
			t.Errorf("writes = %+v", w)
		}
	})
}

// everyActivity is the history of NSR-41, which has one change of each kind
// whose field or value YouTrack translates, as an English instance shows it:
// kind, field, removed and added.
const everyActivity = `created|created||
summary|summary|Dark mode|Dark mode toggle
description|description||Follow the system
fields|Priority|Major|Normal
fields|Phase_2 2026||beta
fields|Estimation||3630
links|Depends on||NSR-40
links|Relates to||NSR-40
links|Parent for|NSR-40|
work|work||Pairing
WorkItemDurationCategory||1w|60h 30m
comments|comments||Ship it
attachments|attachments||dark.png
tags|tag||sso
StarCategory|star||Star
visibility|visible to||Developers
resolved|resolved date||1791350000000
`

func TestActivitiesInAnyLanguage(t *testing.T) {
	args := []string{
		"issue", "activities", "NSR-41", "--category",
		"created,summary,description,fields,links,work,comments,attachments,tags,visibility,resolved,StarCategory,WorkItemDurationCategory",
	}
	for _, spanish := range []bool{false, true} {
		t.Run(map[bool]string{false: "on an English instance", true: "on a Spanish instance"}[spanish]+", the table and the JSON have the canonical names", func(t *testing.T) {
			env, yt := withHistory(t)
			yt.SeedEveryActivity()
			yt.Localized = spanish
			mustRun(t, env, append(args, "--jq", `.[] | "\(.category)|\(.field)|\(.removed | join(","))|\(.added | join(","))"`)...)
			if got := env.Stdout.String(); got != everyActivity {
				t.Errorf("got:\n%s\nwant:\n%s", got, everyActivity)
			}
			env.Reset()
			mustRun(t, env, args...)
			var rows strings.Builder
			for line := range strings.Lines(env.Stdout.String()) {
				_, row, _ := strings.Cut(strings.TrimSuffix(line, "\n"), "\tjdoe\t")
				rows.WriteString(strings.ReplaceAll(row, "\t", "|") + "\n")
			}
			if rows.String() != everyActivity {
				t.Errorf("table:\n%s\nwant:\n%s", rows.String(), everyActivity)
			}
		})
	}

	t.Run("given no change of a link, it does not ask for the link types", func(t *testing.T) {
		env, yt := withHistory(t)
		mustRun(t, env, "issue", "activities", "NSR-40")
		if n := len(requests(yt, http.MethodGet, "/api/issueLinkTypes")); n != 0 {
			t.Errorf("asked %d times", n)
		}
	})

	t.Run("given a link type that is gone, it keeps YouTrack's name", func(t *testing.T) {
		env, yt := withHistory(t)
		yt.SeedEveryActivity()
		yt.LinkTypes = []map[string]any{}
		mustRun(t, env, "issue", "activities", "NSR-41", "-c", "links", "--jq", ".[0].field")
		if got := env.Stdout.String(); got != "Depends on\n" {
			t.Errorf("got %q", got)
		}
	})
}

func TestPeriodsInAnyLanguage(t *testing.T) {
	for _, spanish := range []bool{false, true} {
		t.Run(map[bool]string{false: "on an English instance", true: "on a Spanish instance"}[spanish]+", an estimate reads as it can be typed", func(t *testing.T) {
			env, yt := writable(t)
			yt.Localized = spanish
			const estimate = "1w 2d 4h 30m"
			mustRun(t, env, "issue", "edit", "NSR-40", "--field", "Estimation="+estimate)
			env.Reset()
			mustRun(t, env, "issue", "view", "NSR-40")
			if !strings.Contains(env.Stdout.String(), " "+estimate+"\n") {
				t.Errorf("view:\n%s", env.Stdout)
			}
			const shown = `.customFields[] | select(.name == "Estimation").value | "\(.minutes) \(.presentation)"`
			env.Reset()
			mustRun(t, env, "issue", "view", "NSR-40", "--jq", shown)
			if got := env.Stdout.String(); got != "3630 "+estimate+"\n" {
				t.Errorf("view --json: %q", got)
			}
			env.Reset()
			mustRun(t, env, "issue", "list", "--jq", ".[0] | "+shown)
			if got := env.Stdout.String(); got != "3630 "+estimate+"\n" {
				t.Errorf("list --json: %q", got)
			}
		})
	}
}
