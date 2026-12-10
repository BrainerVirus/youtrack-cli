package customfields

import (
	"strings"
	"testing"
)

// spanishState is a State field as a Spanish instance sends it: canonical
// names plus the localizedName YouTrack shows in its UI.
const spanishState = `{"field":{"name":"State","localizedName":"Estado","fieldType":{"id":"state[1]"}},"bundle":{"values":[
	{"name":"Open","localizedName":"Abierto"},{"name":"In Progress","localizedName":"En curso"},
	{"name":"Fixed","localizedName":"Solucionado"},{"name":"Obsolete","localizedName":"Obsoleto","archived":true},
	{"name":"Normal","localizedName":null}]}}`

func TestResolveFieldLocalizedName(t *testing.T) {
	state := definition(t, spanishState)
	prio := definition(t, `{"field":{"name":"Priority","localizedName":"Prioridad","fieldType":{"id":"enum[1]"}}}`)

	t.Run("given the localized name, it resolves the field and notes the canonical name", func(t *testing.T) {
		d, note, err := ResolveField([]Definition{state, prio}, "Estado", "APP")
		if err != nil || d.Name != "State" || note != `using field "State" for "Estado" (its name in the instance's language)` {
			t.Errorf("got %q, note %q, err %v", d.Name, note, err)
		}
	})

	t.Run("given the localized name in another case, it still resolves", func(t *testing.T) {
		if d, _, err := ResolveField([]Definition{state, prio}, "prioridad", "APP"); err != nil || d.Name != "Priority" {
			t.Errorf("got %q, err %v", d.Name, err)
		}
	})

	t.Run("given the canonical name, it resolves silently", func(t *testing.T) {
		if d, note, err := ResolveField([]Definition{state, prio}, "State", "APP"); err != nil || d.Name != "State" || note != "" {
			t.Errorf("got %q, note %q, err %v", d.Name, note, err)
		}
	})

	t.Run("given a localized name that is another field's name, it refuses naming both", func(t *testing.T) {
		own := definition(t, `{"field":{"name":"Estado","fieldType":{"id":"string"}}}`)
		_, _, err := ResolveField([]Definition{state, own}, "Estado", "APP")
		if err == nil {
			t.Fatal("it resolved")
		}
		for _, want := range []string{`"Estado"`, `"State"`, "does not guess"} {
			if !strings.Contains(err.Error(), want) {
				t.Errorf("err lacks %q: %v", want, err)
			}
		}
	})
}

func TestEncodeLocalizedValues(t *testing.T) {
	state := definition(t, spanishState)
	encode := func(d Definition, raw string) (any, []string, error) {
		var notes []string
		w, err := d.Encode(raw, EncodeOptions{Note: func(s string) { notes = append(notes, s) }})
		if err != nil {
			return nil, notes, err
		}
		return w.Field["value"], notes, nil
	}

	t.Run("given a localized value, it writes the canonical one with a note", func(t *testing.T) {
		v, notes, err := encode(state, "En curso")
		if err != nil || v.(map[string]any)["name"] != "In Progress" {
			t.Fatalf("value %v, err %v", v, err)
		}
		if len(notes) != 1 || notes[0] != `using "In Progress" for "En curso" in field "State" (its name in the instance's language)` {
			t.Errorf("notes = %q", notes)
		}
	})

	t.Run("given a localized value in another case, it still resolves", func(t *testing.T) {
		if v, _, err := encode(state, "solucionado"); err != nil || v.(map[string]any)["name"] != "Fixed" {
			t.Errorf("value %v, err %v", v, err)
		}
	})

	t.Run("given an archived value by its localized name, it is refused as archived", func(t *testing.T) {
		if _, _, err := encode(state, "Obsoleto"); err == nil || !strings.Contains(err.Error(), "archived") {
			t.Errorf("err = %v", err)
		}
	})

	t.Run("given a localized value that is another value's name, it refuses naming both", func(t *testing.T) {
		typ := definition(t, `{"field":{"name":"Type","fieldType":{"id":"enum[1]"}},"bundle":{"values":[
			{"name":"Bug","localizedName":"Error"},{"name":"Error","localizedName":null}]}}`)
		_, _, err := encode(typ, "Error")
		if err == nil {
			t.Fatal("it resolved")
		}
		for _, want := range []string{`"Bug"`, `"Error"`, "does not guess"} {
			if !strings.Contains(err.Error(), want) {
				t.Errorf("err lacks %q: %v", want, err)
			}
		}
	})

	t.Run("given a value with no localized name, it matches as before", func(t *testing.T) {
		if v, notes, err := encode(state, "Normal"); err != nil || v.(map[string]any)["name"] != "Normal" || len(notes) != 0 {
			t.Errorf("value %v, notes %q, err %v", v, notes, err)
		}
	})
}
