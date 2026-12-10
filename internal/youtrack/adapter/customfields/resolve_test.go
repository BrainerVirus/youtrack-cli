package customfields

import (
	"encoding/json"
	"errors"
	"strings"
	"testing"
)

func TestResolveField(t *testing.T) {
	defs := []Definition{{Name: "Priority"}, {Name: "priority"}, {Name: "Fix versions"}, {Name: "Assignees"}, {Name: "Due Date"}, {Name: "Story points"}, {Name: "Category"}}
	accepted := []struct{ name, typed, want, note string }{
		{"given the exact name, an exact match wins over case", "priority", "priority", ""},
		{"given another case, it matches without a note", "FIX VERSIONS", "Fix versions", ""},
		{"given the singular of a plural field, it matches with a note", "Assignee", "Assignees", `using field "Assignees" for "Assignee"`},
		{"given the plural of a singular field, it matches with a note", "Categories", "Category", `using field "Category" for "Categories"`},
		{"given other separators, it matches with a note", "due_date", "Due Date", `using field "Due Date" for "due_date"`},
		{"given separators and a singular together, it matches", "story-point", "Story points", `using field "Story points" for "story-point"`},
	}
	for _, tt := range accepted {
		t.Run(tt.name, func(t *testing.T) {
			d, note, err := ResolveField(defs, tt.typed, "APP")
			if err != nil || d.Name != tt.want || note != tt.note {
				t.Errorf("got %q, note %q, err %v", d.Name, note, err)
			}
		})
	}

	refused := []struct{ name, typed, want string }{
		{"given a misspelling, it only suggests", "Asignees", `project APP has no custom field "Asignees"; did you mean "Assignees"? (`},
		{"given a name far from every field, it suggests nothing and lists the fields", "Severity", "project APP has no custom field \"Severity\" (`ytrack project fields APP` shows their types and values); its fields:\n  Priority\n"},
		{"given a name two fields share ignoring case, it never guesses", "PRIORITY", `did you mean "Priority" or "priority"?`},
	}
	for _, tt := range refused {
		t.Run(tt.name, func(t *testing.T) {
			_, _, err := ResolveField(defs, tt.typed, "APP")
			if err == nil || !strings.Contains(err.Error(), tt.want) {
				t.Errorf("err = %v", err)
			}
		})
	}

	t.Run("given an edit distance of one, the error suggests at most three fields, closest first", func(t *testing.T) {
		many := []Definition{{Name: "Tag"}, {Name: "Tags"}, {Name: "Tab"}, {Name: "Tan"}, {Name: "Tap"}}
		_, _, err := ResolveField(many, "Tax", "APP")
		u, ok := errors.AsType[*UnknownFieldError](err)
		if !ok || len(u.Suggest) != 3 {
			t.Fatalf("err = %v", err)
		}
	})
}

func TestEncodeResolvesValues(t *testing.T) {
	sprint := definition(t, `{"canBeEmpty":true,"field":{"name":"nw-sx-iteration","fieldType":{"id":"version[*]"}},"bundle":{"values":[
		{"name":"Nov 16 – 29, 2026"},{"name":"Nov 30 – Dec 13, 2026"},{"name":"Backlog"},{"name":"Old sprint","archived":true}]}}`)
	prio := definition(t, `{"field":{"name":"Priority","fieldType":{"id":"enum[1]"}},"bundle":{"values":[{"name":"Major"},{"name":"Critical"},{"name":"Minor"}]}}`)
	releases := definition(t, `{"canBeEmpty":true,"field":{"name":"Fix versions","fieldType":{"id":"version[*]"}},"bundle":{"values":[
		{"name":"2.1.5"},{"name":"Fixed (QA)"},{"name":"Release 1/hotfix"},{"name":"In Progress"},{"name":"Sprint 1, 2026"}]}}`)
	encode := func(d Definition, raw string) (string, []string, error) {
		var notes []string
		w, err := d.Encode(raw, EncodeOptions{Note: func(s string) { notes = append(notes, s) }})
		b, _ := json.Marshal(w.Field["value"])
		return string(b), notes, err
	}

	accepted := []struct{ name, raw, want, note string }{
		{"given the cited sprint without its year, it writes the one sprint it begins", "Nov 30 – Dec 13", `[{"name":"Nov 30 – Dec 13, 2026"}]`, `using "Nov 30 – Dec 13, 2026" for "Nov 30 – Dec 13" in field "nw-sx-iteration"`},
		{"given a hyphen for the dash and a doubled space, it writes the sprint", "Nov 30 -  Dec 13, 2026", `[{"name":"Nov 30 – Dec 13, 2026"}]`, `using "Nov 30 – Dec 13, 2026" for "Nov 30 -  Dec 13, 2026" in field "nw-sx-iteration"`},
		{"given an exact value, it adds no note", "Backlog", `[{"name":"Backlog"}]`, ""},
		{"given a list mixing a hyphenated value and another, it splits between them", "Nov 30 - Dec 13, 2026,backlog", `[{"name":"Nov 30 – Dec 13, 2026"},{"name":"Backlog"}]`, `using "Nov 30 – Dec 13, 2026" for "Nov 30 - Dec 13, 2026" in field "nw-sx-iteration"`},
	}
	sprints := definition(t, `{"canBeEmpty":true,"field":{"name":"Sprint","fieldType":{"id":"version[*]"}},"bundle":{"values":[
		{"name":"Sprint 1, 2026"},{"name":"Sprint 1, 2025","archived":true}]}}`)
	t.Run("given an active value exactly, it wins over an archived one silently", func(t *testing.T) {
		if got, notes, err := encode(sprints, "Sprint 1, 2026"); err != nil || got != `[{"name":"Sprint 1, 2026"}]` || len(notes) != 0 {
			t.Errorf("got %s, notes %q, %v", got, notes, err)
		}
	})
	t.Run("given a prefix the value continues with a space or a comma, it writes the one value", func(t *testing.T) {
		for raw, want := range map[string]string{"In": `[{"name":"In Progress"}]`, "Sprint 1": `[{"name":"Sprint 1, 2026"}]`} {
			if got, notes, err := encode(releases, raw); err != nil || got != want || len(notes) != 1 {
				t.Errorf("%s: got %s, notes %q, %v", raw, got, notes, err)
			}
		}
	})
	for _, tt := range accepted {
		t.Run(tt.name, func(t *testing.T) {
			got, notes, err := encode(sprint, tt.raw)
			if err != nil || got != tt.want {
				t.Fatalf("got %s, %v", got, err)
			}
			if strings.Join(notes, "|") != tt.note {
				t.Errorf("notes = %q", notes)
			}
		})
	}

	refused := []struct {
		name string
		d    Definition
		raw  string
		want string
	}{
		{"given a prefix two sprints share, it never guesses", sprint, "Nov", `"Nov" matches more than one value; did you mean "Nov 16 – 29, 2026" or "Nov 30 – Dec 13, 2026"?`},
		{"given a prefix that stops inside a word, it only suggests", sprint, "Nov 3", `invalid value "Nov 3" for field "nw-sx-iteration"; did you mean "Nov 30 – Dec 13, 2026"? valid values:`},
		{"given a partial word, it only suggests", prio, "crit", `invalid value "crit" for field "Priority"; did you mean "Critical"? valid values:`},
		{"given a value one edit away, it only suggests", prio, "Majr", `did you mean "Major"?`},
		{"given an archived value, it says so instead of matching a prefix", sprint, "old sprint", `invalid value "old sprint" for field "nw-sx-iteration": it is archived`},
		{"given an archived value with a comma, it keeps it whole and says it is archived", sprints, "Sprint 1, 2025", `invalid value "Sprint 1, 2025" for field "Sprint": it is archived`},
		{"given a prefix of an active and an archived value, it never picks the active one", sprints, "Sprint 1", `"Sprint 1" matches more than one value ("Sprint 1, 2025" is archived); did you mean "Sprint 1, 2026" or "Sprint 1, 2025"?`},
		{"given a version the bundle lacks, it never writes a longer one past a dot", releases, "2.1", `invalid value "2.1" for field "Fix versions"; did you mean "2.1.5"?`},
		{"given a release the bundle lacks, it never writes one past a slash", releases, "Release 1", `invalid value "Release 1" for field "Fix versions"; did you mean "Release 1/hotfix"?`},
		{"given a value the bundle lacks, it never writes one with a bracketed qualifier", releases, "Fixed", `invalid value "Fixed" for field "Fix versions"; did you mean "Fixed (QA)"?`},
	}
	for _, tt := range refused {
		t.Run(tt.name, func(t *testing.T) {
			if _, _, err := encode(tt.d, tt.raw); err == nil || !strings.Contains(err.Error(), tt.want) {
				t.Errorf("err = %v", err)
			}
		})
	}
}

func TestEncodeResolvesUsers(t *testing.T) {
	d := definition(t, `{"canBeEmpty":true,"field":{"name":"Assignees","fieldType":{"id":"user[*]"}}}`)
	d.SetUsers([]User{
		{Login: "jdoe", FullName: "Jane Doe", Email: "jane@example.com"},
		{Login: "jane", FullName: "Jane Smith"},
		{Login: "akim", FullName: "Alex Kim"},
		{Login: "akim2", FullName: "Alex  Kim"},
	})
	encode := func(raw string) (string, []string, error) {
		var notes []string
		w, err := d.Encode(raw, EncodeOptions{Note: func(s string) { notes = append(notes, s) }})
		b, _ := json.Marshal(w.Field["value"])
		return string(b), notes, err
	}
	for raw, want := range map[string]string{
		"jane":             `[{"login":"jane"}]`,
		"Jane Doe":         `[{"login":"jdoe"}]`,
		"jane@EXAMPLE.com": `[{"login":"jdoe"}]`,
		"jane smith, akim": `[{"login":"jane"},{"login":"akim"}]`,
	} {
		if got, _, err := encode(raw); err != nil || got != want {
			t.Errorf("%s: got %s, %v", raw, got, err)
		}
	}
	t.Run("given a login, it beats a full name and adds no note", func(t *testing.T) {
		if _, notes, _ := encode("jane"); len(notes) != 0 {
			t.Errorf("notes = %q", notes)
		}
	})
	t.Run("given a full name, it notes the login used", func(t *testing.T) {
		if _, notes, _ := encode("Jane Doe"); strings.Join(notes, "|") != `using login "jdoe" for "Jane Doe" in field "Assignees"` {
			t.Errorf("notes = %q", notes)
		}
	})
	t.Run("given a full name two users share, it never guesses", func(t *testing.T) {
		if _, _, err := encode("alex kim"); err == nil || !strings.Contains(err.Error(), `"alex kim" matches more than one user; did you mean "akim" or "akim2"?`) {
			t.Errorf("err = %v", err)
		}
	})
	t.Run("given a full name with a comma, it keeps it one user", func(t *testing.T) {
		d := definition(t, `{"canBeEmpty":true,"field":{"name":"Assignees","fieldType":{"id":"user[*]"}}}`)
		d.SetUsers([]User{{Login: "dzed", FullName: "Doe, Zed"}, {Login: "akim", FullName: "Alex Kim"}})
		w, err := d.Encode("Doe, Zed, akim", EncodeOptions{})
		if b, _ := json.Marshal(w.Field["value"]); err != nil || string(b) != `[{"login":"dzed"},{"login":"akim"}]` {
			t.Errorf("got %s, %v", b, err)
		}
	})
	t.Run("given a full name with a comma whose pieces are also logins, it never guesses", func(t *testing.T) {
		d := definition(t, `{"canBeEmpty":true,"field":{"name":"Assignees","fieldType":{"id":"user[*]"}}}`)
		d.SetUsers([]User{{Login: "dzed", FullName: "Doe, Zed"}, {Login: "doe"}, {Login: "zed"}})
		_, err := d.Encode("Doe, Zed", EncodeOptions{})
		if want := `invalid value "Doe, Zed" for field "Assignees": "Doe, Zed" is a full name and also a list of logins; write doe,zed for the logins, or the comma in the name as \,; did you mean "dzed", "doe" or "zed"?`; err == nil || err.Error() != want {
			t.Errorf("err = %v", err)
		}
		w, err := d.Encode(`Doe\, Zed`, EncodeOptions{})
		if b, _ := json.Marshal(w.Field["value"]); err != nil || string(b) != `[{"login":"dzed"}]` {
			t.Errorf("escaped: got %s, %v", b, err)
		}
	})
	t.Run("given part of a name, it suggests logins only", func(t *testing.T) {
		if _, _, err := encode("Jane"); err != nil {
			t.Fatalf("jane is a login: %v", err)
		}
		if _, _, err := encode("Smith"); err == nil || !strings.Contains(err.Error(), `did you mean "jane"?`) {
			t.Errorf("err = %v", err)
		}
	})
}

func TestEncodePrefixBoundary(t *testing.T) {
	loose := definition(t, `{"canBeEmpty":true,"field":{"name":"Fix versions","fieldType":{"id":"version[*]"}},"bundle":{"values":[
		{"name":"v1-rc"},{"name":"2.1 – 2.2"},{"name":"Fixed-(QA)"},{"name":"Release 1-/hotfix"},{"name":"v2 beta"}]}}`)
	tight := definition(t, `{"canBeEmpty":true,"field":{"name":"Fix versions","fieldType":{"id":"version[*]"}},"bundle":{"values":[
		{"name":"2.1—2.2"},{"name":"Fixed,(QA)"},{"name":"3.0, 2026"},{"name":"Nov 30 – Dec 13, 2026"},{"name":"In Progress"},{"name":"Sprint 1 , 2026"}]}}`)
	encode := func(d Definition, raw string) (string, []string, error) {
		var notes []string
		w, err := d.Encode(raw, EncodeOptions{Note: func(s string) { notes = append(notes, s) }})
		b, _ := json.Marshal(w.Field["value"])
		return string(b), notes, err
	}

	refused := []struct {
		name string
		d    Definition
		raw  string
		want string
	}{
		{"given a version that a value continues with a hyphen, it only suggests", loose, "v1", `invalid value "v1" for field "Fix versions"; did you mean "v1-rc"?`},
		{"given a version that starts a spaced version range, it only suggests", loose, "2.1", `invalid value "2.1" for field "Fix versions"; did you mean "2.1 – 2.2"?`},
		{"given a version that starts an unspaced version range, it only suggests", tight, "2.1", `invalid value "2.1" for field "Fix versions"; did you mean "2.1—2.2"?`},
		{"given a version that a value continues with a space and a word, it only suggests", loose, "v2", `invalid value "v2" for field "Fix versions"; did you mean "v2 beta"?`},
		{"given a value continued by a hyphen and a bracket, it only suggests", loose, "Fixed", `invalid value "Fixed" for field "Fix versions"; did you mean "Fixed-(QA)"?`},
		{"given a value continued by a comma without a space, it only suggests", tight, "Fixed", `invalid value "Fixed" for field "Fix versions"; did you mean "Fixed,(QA)"?`},
		{"given a value continued by a hyphen and a slash, it only suggests", loose, "Release 1", `invalid value "Release 1" for field "Fix versions"; did you mean "Release 1-/hotfix"?`},
	}
	for _, tt := range refused {
		t.Run(tt.name, func(t *testing.T) {
			if got, _, err := encode(tt.d, tt.raw); err == nil || !strings.Contains(err.Error(), tt.want) {
				t.Errorf("wrote %s, err = %v", got, err)
			}
		})
	}

	accepted := []struct{ name, raw, want string }{
		{"given a sprint whose dash has spaces around it, it writes the sprint", "Nov 30 – Dec 13", `[{"name":"Nov 30 – Dec 13, 2026"}]`},
		{"given a word the value continues with a space, it writes the value", "In", `[{"name":"In Progress"}]`},
		{"given a version the value continues with a comma and a space, it writes the value", "3.0", `[{"name":"3.0, 2026"}]`},
		{"given a name the value continues with a spaced comma, it writes the value", "Sprint 1", `[{"name":"Sprint 1 , 2026"}]`},
	}
	for _, tt := range accepted {
		t.Run(tt.name, func(t *testing.T) {
			if got, notes, err := encode(tight, tt.raw); err != nil || got != tt.want || len(notes) != 1 {
				t.Errorf("got %s, notes %q, %v", got, notes, err)
			}
		})
	}
}

func TestEncodeUserCommasAndMessages(t *testing.T) {
	users := func(us ...User) Definition {
		d := definition(t, `{"canBeEmpty":true,"field":{"name":"Assignees","fieldType":{"id":"user[*]"}}}`)
		d.SetUsers(us)
		return d
	}
	t.Run("given a full name with an unspaced comma whose pieces are logins, it refuses like the spaced one", func(t *testing.T) {
		d := users(User{Login: "dzed", FullName: "Doe, Zed"}, User{Login: "doe"}, User{Login: "zed"})
		w, err := d.Encode("Doe,Zed", EncodeOptions{})
		want := `invalid value "Doe,Zed" for field "Assignees": "Doe,Zed" is a full name and also a list of logins; write doe,zed for the logins, or the comma in the name as \,; did you mean "dzed", "doe" or "zed"?`
		if err == nil || err.Error() != want {
			b, _ := json.Marshal(w.Field["value"])
			t.Errorf("wrote %s, err = %v", b, err)
		}
	})
	t.Run("given a full name with an unspaced comma, it keeps it one user", func(t *testing.T) {
		d := users(User{Login: "dzed", FullName: "Doe, Zed"}, User{Login: "akim", FullName: "Alex Kim"})
		for _, raw := range []string{"Doe,Zed,akim", "Doe ,Zed, akim"} {
			w, err := d.Encode(raw, EncodeOptions{})
			if b, _ := json.Marshal(w.Field["value"]); err != nil || string(b) != `[{"login":"dzed"},{"login":"akim"}]` {
				t.Errorf("%s: got %s, %v", raw, b, err)
			}
		}
	})
	t.Run("given a single-user field and a full name with an unspaced comma, it writes the user", func(t *testing.T) {
		d := definition(t, `{"canBeEmpty":true,"field":{"name":"Assignee","fieldType":{"id":"user[1]"}}}`)
		d.SetUsers([]User{{Login: "dzed", FullName: "Doe, Zed"}})
		w, err := d.Encode("Doe,Zed", EncodeOptions{})
		if b, _ := json.Marshal(w.Field["value"]); err != nil || string(b) != `{"login":"dzed"}` {
			t.Errorf("got %s, %v", b, err)
		}
	})
	t.Run("given a login that is also the full name's owner, it names each candidate once", func(t *testing.T) {
		d := users(User{Login: "bob", FullName: "Smith, Bob"}, User{Login: "smith"})
		_, err := d.Encode("Smith, Bob", EncodeOptions{})
		if err == nil || !strings.HasSuffix(err.Error(), `did you mean "bob" or "smith"?`) {
			t.Errorf("err = %v", err)
		}
	})
	t.Run("given logins that differ only by case, it names both as they are", func(t *testing.T) {
		d := users(User{Login: "Zed", FullName: "Doe, Zed"}, User{Login: "doe"}, User{Login: "zed"})
		_, err := d.Encode("Doe, zed", EncodeOptions{})
		if err == nil || !strings.HasSuffix(err.Error(), `did you mean "Zed", "doe" or "zed"?`) {
			t.Errorf("err = %v", err)
		}
	})
	t.Run("given values that differ only by case, it names both as they are", func(t *testing.T) {
		d := definition(t, `{"field":{"name":"State","fieldType":{"id":"state[1]"}},"bundle":{"values":[{"name":"Done"},{"name":"done"}]}}`)
		_, err := d.Encode("DONE", EncodeOptions{})
		if err == nil || !strings.Contains(err.Error(), `did you mean "Done" or "done"?`) {
			t.Errorf("err = %v", err)
		}
	})
}

func TestEncodeValueCommas(t *testing.T) {
	multi := definition(t, `{"canBeEmpty":true,"field":{"name":"Fix versions","fieldType":{"id":"version[*]"}},"bundle":{"values":[
		{"name":"A"},{"name":"B"},{"name":"A, B"},{"name":"Q3"},{"name":"2026"},{"name":"Q3, 2026"},{"name":"1.0"},{"name":"1.0, 2026"},{"name":"C,D"}]}}`)
	single := definition(t, `{"canBeEmpty":true,"field":{"name":"Release","fieldType":{"id":"version[1]"}},"bundle":{"values":[{"name":"A, B"},{"name":"Q3, 2026"}]}}`)
	encode := func(d Definition, raw string) (string, error) {
		w, err := d.Encode(raw, EncodeOptions{})
		b, _ := json.Marshal(w.Field["value"])
		return string(b), err
	}

	accepted := []struct{ name, raw, want string }{
		{"given two values joined by an unspaced comma, it writes both, never the value with a spaced comma", "A,B", `[{"name":"A"},{"name":"B"}]`},
		{"given a quarter and a year joined by an unspaced comma, it writes both", "Q3,2026", `[{"name":"Q3"},{"name":"2026"}]`},
		{"given a version and a year joined by an unspaced comma, it writes both", "1.0,2026", `[{"name":"1.0"},{"name":"2026"}]`},
		{"given a spaced comma, it writes the one value that has it", "A, B", `[{"name":"A, B"}]`},
		{"given spaces on both sides of the comma, it writes the one value", "Q3 , 2026", `[{"name":"Q3, 2026"}]`},
		{"given a space only before the comma, it is a separator", "Q3 ,2026", `[{"name":"Q3"},{"name":"2026"}]`},
		{"given a value with a spaced comma next to others, it splits only at the unspaced ones", "A, B,Q3,1.0, 2026", `[{"name":"A, B"},{"name":"Q3"},{"name":"1.0, 2026"}]`},
		{"given an escaped comma, it writes the value whose comma has no space", `C\,D`, `[{"name":"C,D"}]`},
	}
	for _, tt := range accepted {
		t.Run(tt.name, func(t *testing.T) {
			if got, err := encode(multi, tt.raw); err != nil || got != tt.want {
				t.Errorf("got %s, %v", got, err)
			}
		})
	}

	t.Run("given a value whose own comma has no space, typed without the escape, it splits there", func(t *testing.T) {
		if got, err := encode(multi, "C,D"); err == nil {
			t.Errorf("wrote %s", got)
		}
	})
	t.Run("given a single-value field and an unspaced comma, it only suggests the value with a spaced one", func(t *testing.T) {
		for raw, want := range map[string]string{"A,B": `did you mean "A, B"?`, "Q3,2026": `did you mean "Q3, 2026"?`} {
			if got, err := encode(single, raw); err == nil || !strings.Contains(err.Error(), want) {
				t.Errorf("%s: wrote %s, err = %v", raw, got, err)
			}
		}
	})
}

func TestEncodeUserListOfExactLogins(t *testing.T) {
	d := definition(t, `{"canBeEmpty":true,"field":{"name":"Assignees","fieldType":{"id":"user[*]"}}}`)
	d.SetUsers([]User{{Login: "ab", FullName: "A, B"}, {Login: "a"}, {Login: "b"}})
	t.Run("given exact logins joined by an unspaced comma, it writes the logins", func(t *testing.T) {
		w, err := d.Encode("a,b", EncodeOptions{})
		if b, _ := json.Marshal(w.Field["value"]); err != nil || string(b) != `[{"login":"a"},{"login":"b"}]` {
			t.Errorf("got %s, %v", b, err)
		}
	})
	t.Run("given the full name, with or without the space, it never guesses", func(t *testing.T) {
		for _, raw := range []string{"A, B", "A,B", "a, b"} {
			if _, err := d.Encode(raw, EncodeOptions{}); err == nil || !strings.Contains(err.Error(), "is a full name and also a list of logins") {
				t.Errorf("%s: err = %v", raw, err)
			}
		}
	})
	t.Run("given the escaped comma, it writes the user", func(t *testing.T) {
		w, err := d.Encode(`A\, B`, EncodeOptions{})
		if b, _ := json.Marshal(w.Field["value"]); err != nil || string(b) != `[{"login":"ab"}]` {
			t.Errorf("got %s, %v", b, err)
		}
	})
}
