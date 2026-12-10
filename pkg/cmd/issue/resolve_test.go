package issue_test

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// sprintField is a multi-value version field named like the cited sessions'
// iteration field, with two sprints that share the prefix "Nov".
const sprintField = `{"$type": "VersionProjectCustomField", "id": "93-30", "canBeEmpty": true, "issueType": "MultiVersionIssueCustomField",
 "field": {"$type": "CustomField", "id": "58-30", "name": "nw-sx-iteration", "fieldType": {"$type": "FieldType", "id": "version[*]"}},
 "bundle": {"$type": "VersionBundle", "id": "68-30", "values": [
   {"$type": "VersionBundleElement", "id": "71-31", "name": "Nov 16 – 29, 2026", "archived": false},
   {"$type": "VersionBundleElement", "id": "71-32", "name": "Nov 30 – Dec 13, 2026", "archived": false},
   {"$type": "VersionBundleElement", "id": "71-33", "name": "Backlog", "archived": false}]}}`

// addNSRField adds a custom field definition (wire JSON) to project NSR.
func addNSRField(t *testing.T, yt *cmdtest.FakeYouTrack, wire string) {
	t.Helper()
	var def map[string]any
	if err := json.Unmarshal([]byte(wire), &def); err != nil {
		t.Fatal(err)
	}
	yt.ProjectFields["0-12"] = append(yt.ProjectFields["0-12"], def)
}

// pluralAssignees turns NSR's Assignee field into a multi-value Assignees
// field, as on the cited instance, whose users have e-mail addresses and
// two of whom share a full name.
func pluralAssignees(t *testing.T, yt *cmdtest.FakeYouTrack) {
	t.Helper()
	for _, d := range yt.ProjectFields["0-12"] {
		f := d["field"].(map[string]any)
		if f["name"] != "Assignee" {
			continue
		}
		f["name"] = "Assignees"
		f["fieldType"] = map[string]any{"$type": "FieldType", "id": "user[*]"}
		d["issueType"] = "MultiUserIssueCustomField"
		d["bundle"] = map[string]any{"$type": "UserBundle", "id": "68-4", "aggregatedUsers": []any{
			map[string]any{"$type": "User", "id": "1-3", "login": "jdoe", "fullName": "John Doe", "email": "john.doe@example.com"},
			map[string]any{"$type": "User", "id": "1-7", "login": "jroe", "fullName": "Jane Roe", "email": "jane@example.com"},
			map[string]any{"$type": "User", "id": "1-8", "login": "akim", "fullName": "Alex Kim"},
			map[string]any{"$type": "User", "id": "1-9", "login": "akim2", "fullName": "Alex Kim"},
		}}
		return
	}
	t.Fatal("NSR has no Assignee field")
}

// sentField returns the custom field called name in the last issue create.
func sentField(t *testing.T, yt *cmdtest.FakeYouTrack, name string) map[string]any {
	t.Helper()
	for _, cf := range lastPost(t, yt, "/api/issues")["customFields"].([]any) {
		if m := cf.(map[string]any); m["name"] == name {
			return m
		}
	}
	t.Fatalf("no custom field %q was sent", name)
	return nil
}

func TestFieldValueResolution(t *testing.T) {
	t.Run("given a sprint without its year, it writes the one sprint that starts so and notes it", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, sprintField)
		mustRun(t, env, "issue", "create", "-p", "NSR", "-s", "x", "--field", "nw-sx-iteration=Nov 30 – Dec 13")
		want := []any{map[string]any{"name": "Nov 30 – Dec 13, 2026"}}
		if got := sentField(t, yt, "nw-sx-iteration")["value"]; !reflect.DeepEqual(got, want) {
			t.Errorf("value = %v", got)
		}
		if !strings.Contains(env.Stderr.String(), `using "Nov 30 – Dec 13, 2026" for "Nov 30 – Dec 13" in field "nw-sx-iteration"`) {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})

	t.Run("given a sprint typed with a hyphen for the dash, it writes the sprint", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, sprintField)
		mustRun(t, env, "issue", "create", "-p", "NSR", "-s", "x", "--field", "nw-sx-iteration=nov 30 - dec 13, 2026")
		want := []any{map[string]any{"name": "Nov 30 – Dec 13, 2026"}}
		if got := sentField(t, yt, "nw-sx-iteration")["value"]; !reflect.DeepEqual(got, want) {
			t.Errorf("value = %v", got)
		}
	})

	t.Run("given a prefix two sprints share, it never guesses: it lists both and creates nothing", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, sprintField)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "nw-sx-iteration=Nov"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `"Nov" matches more than one value; did you mean "Nov 16 – 29, 2026" or "Nov 30 – Dec 13, 2026"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given a version the bundle lacks, it suggests a longer one past a dot instead of writing it", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, `{"$type": "VersionProjectCustomField", "id": "93-41", "canBeEmpty": true, "issueType": "SingleVersionIssueCustomField",
			"field": {"$type": "CustomField", "id": "58-41", "name": "Release", "fieldType": {"$type": "FieldType", "id": "version[1]"}},
			"bundle": {"$type": "VersionBundle", "id": "68-41", "values": [{"$type": "VersionBundleElement", "id": "71-41", "name": "2.1.5", "archived": false}]}}`)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Release=2.1"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `invalid value "2.1" for field "Release"; did you mean "2.1.5"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given an archived sprint with a comma, it says it is archived instead of splitting it", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, `{"$type": "VersionProjectCustomField", "id": "93-42", "canBeEmpty": true, "issueType": "MultiVersionIssueCustomField",
			"field": {"$type": "CustomField", "id": "58-42", "name": "Sprint", "fieldType": {"$type": "FieldType", "id": "version[*]"}},
			"bundle": {"$type": "VersionBundle", "id": "68-42", "values": [
				{"$type": "VersionBundleElement", "id": "71-42", "name": "Sprint 1, 2026", "archived": false},
				{"$type": "VersionBundleElement", "id": "71-43", "name": "Sprint 1, 2025", "archived": true}]}}`)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Sprint=Sprint 1, 2025"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `invalid value "Sprint 1, 2025" for field "Sprint": it is archived`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given a value that is only part of a word, it suggests the value instead of writing it", func(t *testing.T) {
		env, yt := writable(t)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Priority=Crit"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `invalid value "Crit" for field "Priority"; did you mean "Critical"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given Assignee in a project whose field is Assignees, it writes Assignees and notes it", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		mustRun(t, env, "issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignee=jroe")
		want := map[string]any{"name": "Assignees", "$type": "MultiUserIssueCustomField", "value": []any{map[string]any{"login": "jroe"}}}
		if got := sentField(t, yt, "Assignees"); !reflect.DeepEqual(got, want) {
			t.Errorf("field = %v", got)
		}
		if !strings.Contains(env.Stderr.String(), `using field "Assignees" for "Assignee"`) {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})

	t.Run("given --assignee in a project whose field is Assignees, edit writes Assignees", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		mustRun(t, env, "issue", "edit", "NSR-40", "--assignee", "me")
		body := lastPost(t, yt, "/api/issues/NSR-40")
		want := []any{map[string]any{"name": "Assignees", "$type": "MultiUserIssueCustomField", "value": []any{map[string]any{"login": "jdoe"}}}}
		if !reflect.DeepEqual(body["customFields"], want) {
			t.Errorf("customFields = %v", body["customFields"])
		}
	})

	t.Run("given a user's full name or e-mail, it writes the one user's login and notes it", func(t *testing.T) {
		for value, login := range map[string]string{"Jane Roe": "jroe", "john doe": "jdoe", "JOHN.DOE@example.com": "jdoe"} {
			env, yt := writable(t)
			pluralAssignees(t, yt)
			mustRun(t, env, "issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignees="+value)
			want := []any{map[string]any{"login": login}}
			if got := sentField(t, yt, "Assignees")["value"]; !reflect.DeepEqual(got, want) {
				t.Errorf("%s: value = %v", value, got)
			}
			if !strings.Contains(env.Stderr.String(), `using login "`+login+`" for "`+value+`"`) {
				t.Errorf("%s: stderr = %q", value, env.Stderr)
			}
		}
	})

	t.Run("given a full name with a comma whose pieces are also logins, it refuses instead of writing two users", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		for _, d := range yt.ProjectFields["0-12"] {
			if d["field"].(map[string]any)["name"] == "Assignees" {
				b := d["bundle"].(map[string]any)
				b["aggregatedUsers"] = append(b["aggregatedUsers"].([]any),
					map[string]any{"$type": "User", "id": "1-10", "login": "dzed", "fullName": "Doe, Zed"},
					map[string]any{"$type": "User", "id": "1-11", "login": "doe", "fullName": "Dana Doe"},
					map[string]any{"$type": "User", "id": "1-12", "login": "zed", "fullName": "Zed Zee"})
			}
		}
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignees=Doe, Zed"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `"Doe, Zed" is a full name and also a list of logins`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given a version that a value continues with a dash, it suggests the value instead of writing it", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, `{"$type": "VersionProjectCustomField", "id": "93-43", "canBeEmpty": true, "issueType": "SingleVersionIssueCustomField",
			"field": {"$type": "CustomField", "id": "58-43", "name": "Release", "fieldType": {"$type": "FieldType", "id": "version[1]"}},
			"bundle": {"$type": "VersionBundle", "id": "68-43", "values": [{"$type": "VersionBundleElement", "id": "71-44", "name": "2.1 – 2.2", "archived": false}]}}`)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Release=2.1"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `invalid value "2.1" for field "Release"; did you mean "2.1 – 2.2"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given two values joined by an unspaced comma and a value with a spaced one, it writes the two values", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, `{"$type": "VersionProjectCustomField", "id": "93-44", "canBeEmpty": true, "issueType": "MultiVersionIssueCustomField",
			"field": {"$type": "CustomField", "id": "58-44", "name": "Quarters", "fieldType": {"$type": "FieldType", "id": "version[*]"}},
			"bundle": {"$type": "VersionBundle", "id": "68-44", "values": [
				{"$type": "VersionBundleElement", "id": "71-45", "name": "Q3", "archived": false},
				{"$type": "VersionBundleElement", "id": "71-46", "name": "2026", "archived": false},
				{"$type": "VersionBundleElement", "id": "71-47", "name": "Q3, 2026", "archived": false}]}}`)
		mustRun(t, env, "issue", "create", "-p", "NSR", "-s", "x", "--field", "Quarters=Q3,2026")
		want := []any{map[string]any{"name": "Q3"}, map[string]any{"name": "2026"}}
		if got := sentField(t, yt, "Quarters")["value"]; !reflect.DeepEqual(got, want) {
			t.Errorf("value = %v", got)
		}
	})

	t.Run("given a full name with an unspaced comma whose pieces are logins, it refuses naming each candidate once", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		for _, d := range yt.ProjectFields["0-12"] {
			if d["field"].(map[string]any)["name"] == "Assignees" {
				b := d["bundle"].(map[string]any)
				b["aggregatedUsers"] = append(b["aggregatedUsers"].([]any),
					map[string]any{"$type": "User", "id": "1-10", "login": "zed", "fullName": "Doe, Zed"},
					map[string]any{"$type": "User", "id": "1-11", "login": "doe", "fullName": "Dana Doe"})
			}
		}
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignees=Doe,Zed"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `"Doe,Zed" is a full name and also a list of logins; write doe,zed for the logins, or the comma in the name as \,; did you mean "zed" or "doe"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given a full name two users share, it lists their logins and creates nothing", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignees=Alex Kim"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `"Alex Kim" matches more than one user; did you mean "akim" or "akim2"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given a misspelt field name, it suggests the field and creates nothing", func(t *testing.T) {
		env, yt := writable(t)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Prority=Major"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `project NSR has no custom field "Prority"; did you mean "Priority"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given a name that two fields share once normalised, it never guesses", func(t *testing.T) {
		env, yt := writable(t)
		addNSRField(t, yt, `{"$type": "SimpleProjectCustomField", "id": "93-40", "canBeEmpty": true, "issueType": "SimpleIssueCustomField",
			"field": {"$type": "CustomField", "id": "58-40", "name": "Fix-version", "fieldType": {"$type": "FieldType", "id": "string"}}}`)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "fix version=2026.3"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `did you mean "Fix versions" or "Fix-version"?`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("given two names for one field, it refuses instead of writing it twice", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		if code := env.Run("issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignees=jroe", "--assignee", "me"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		if want := `"Assignees" and "Assignee" both set field "Assignees"`; !strings.Contains(env.Stderr.String(), want) {
			t.Errorf("stderr = %q", env.Stderr)
		}
		if len(requests(yt, "POST", "/api/issues")) != 0 {
			t.Error("it created an issue")
		}
	})

	t.Run("on a localized instance, a resolved field is written through REST, never as English command words", func(t *testing.T) {
		env, yt := writable(t)
		yt.Localized = true
		pluralAssignees(t, yt)
		mustRun(t, env, "issue", "edit", "NSR-40", "--field", "assignee=Jane Roe")
		if n := len(requests(yt, "POST", "/api/commands")); n != 0 {
			t.Errorf("sent %d commands", n)
		}
		want := []any{map[string]any{"name": "Assignees", "$type": "MultiUserIssueCustomField", "value": []any{map[string]any{"login": "jroe"}}}}
		if got := lastPost(t, yt, "/api/issues/NSR-40")["customFields"]; !reflect.DeepEqual(got, want) {
			t.Errorf("customFields = %v", got)
		}
	})

	t.Run("given --json, a resolved write prints only the JSON on stdout", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		mustRun(t, env, "issue", "create", "-p", "NSR", "-s", "x", "--field", "Assignee=jroe", "--json", "idReadable")
		if got := env.Stdout.String(); got != "{\"idReadable\":\"NSR-102\"}\n" {
			t.Errorf("stdout = %q", got)
		}
	})
}

func TestIssueCommandFieldHint(t *testing.T) {
	t.Run("given a command YouTrack rejects at a near field name, it suggests the field and --field", func(t *testing.T) {
		env, yt := writable(t)
		pluralAssignees(t, yt)
		if code := env.Run("issue", "command", "NSR-40", "Assignee jroe"); code != 1 {
			t.Fatalf("exit %d", code)
		}
		errText := env.Stderr.String()
		for _, want := range []string{`did you mean field "Assignees"?`, "`ytrack issue edit NSR-40 --field 'Assignees=<value>'` sets it through the REST API, without command words"} {
			if !strings.Contains(errText, want) {
				t.Errorf("stderr lacks %q:\n%s", want, errText)
			}
		}
	})

	t.Run("given --dry-run and a command that names a field exactly, it adds no field hint", func(t *testing.T) {
		env, _ := writable(t)
		_ = env.Run("issue", "command", "NSR-40", "State Bogus", "--dry-run")
		if strings.Contains(env.Stderr.String(), "did you mean field") {
			t.Errorf("stderr = %q", env.Stderr)
		}
	})
}
