package cmdtest

import "strings"

// spanish holds the names a Spanish YouTrack instance shows for the sample
// built-in fields, values and link types, as its REST API returns them in
// localizedName (the name attributes stay English). Normal has none, as on
// YouTrack.
var spanish = map[string]string{
	"Priority": "Prioridad", "Type": "Tipo", "State": "Estado", "Assignee": "Usuario asignado",
	"Subsystem":    "Subsistema",
	"Show-stopper": "Obstaculizador", "Major": "Mayor", "Critical": "Crítico", "Minor": "Menor",
	"Bug": "Error", "Feature": "Funcionalidad", "Task": "Tarea",
	"Open": "Abierto", "In Progress": "En curso", "Fixed": "Solucionado",
	// link types and their phrases
	"Relates": "Relaciones", "relates to": "se refiere a",
	"Depend": "Dependencia", "is required for": "se necesita para", "depends on": "depende de",
	"Duplicate": "Duplicado", "is duplicated by": "es duplicado de", "duplicates": "duplicados",
	"Subtask": "Subtarea", "parent for": "primario de", "subtask of": "subtarea de",
	// what an activity's field is called, and the tag behind a star
	"created": "creado", "summary": "resumen", "description": "descripción",
	"resolved date": "fecha de resolución", "comments": "comentarios",
	"attachments": "archivos adjuntos", "tag": "etiqueta", "work": "trabajo",
	"visible to": "visible para", "star": "estrella", "Relates to": "Se refiere a",
	"Depends on": "Depende de", "Parent for": "Primario de",
	"Star": "Marcar con estrella",
}

// localizedValueTypes are the bundle elements that have a localizedName
// (LocalizableBundleElement); versions, builds and owned values do not.
var localizedValueTypes = map[string]bool{"EnumBundleElement": true, "StateBundleElement": true}

// localizeDefs returns a deep copy of project custom field definitions
// with the localizedName of each field and enum or state value, as a
// Spanish instance has them, when Localized is set; an element that
// already has a localizedName keeps it. The caller holds mu.
func (yt *FakeYouTrack) localizeDefs(defs []map[string]any) []map[string]any {
	if !yt.Localized {
		return defs
	}
	out, _ := normalize(defs).([]any)
	res := make([]map[string]any, len(out))
	for i, d := range out {
		m := d.(map[string]any)
		if f, ok := m["field"].(map[string]any); ok {
			setLocalized(f, "localizedName", f["name"])
		}
		if b, ok := m["bundle"].(map[string]any); ok {
			vals, _ := b["values"].([]any)
			for _, v := range vals {
				if e, _ := v.(map[string]any); localizedValueTypes[asString(e["$type"])] {
					setLocalized(e, "localizedName", e["name"])
				}
			}
		}
		res[i] = m
	}
	return res
}

// localizeLinkType adds a link type's localized name and phrases when
// Localized is set.
func (yt *FakeYouTrack) localizeLinkType(t map[string]any) map[string]any {
	if !yt.Localized {
		return t
	}
	m := normalize(t).(map[string]any)
	setLocalized(m, "localizedName", m["name"])
	setLocalized(m, "localizedSourceToTarget", m["sourceToTarget"])
	setLocalized(m, "localizedTargetToSource", m["targetToSource"])
	return m
}

// localizeTexts translates, in an answer about to be sent, the attributes
// that YouTrack has only in the instance's language: the name of an
// activity's field (and, for work items, its id), the name of the star and
// the presentation of a period (measured on Cloud 2026.3, Spanish).
func localizeTexts(v any) {
	switch t := v.(type) {
	case []any:
		for _, e := range t {
			localizeTexts(e)
		}
	case map[string]any:
		translate := func(attrs ...string) {
			for _, a := range attrs {
				if l, ok := spanish[asString(t[a])]; ok {
					t[a] = l
				}
			}
		}
		switch asString(t["$type"]) {
		case "WorkItemFilterField":
			translate("id", "name", "presentation")
		case "CustomFilterField", "PredefinedFilterField", "LinkTypeFilterField":
			translate("name", "presentation")
		case "StarWatchFolder":
			translate("name")
		case "PeriodValue", "DurationValue":
			if p, ok := t["presentation"].(string); ok {
				t["presentation"] = strings.ReplaceAll(p, "w", "s") // semanas
			}
		}
		for _, e := range t {
			localizeTexts(e)
		}
	}
}

func setLocalized(m map[string]any, attr string, name any) {
	if _, ok := m[attr]; ok {
		return
	}
	if l, ok := spanish[asString(name)]; ok {
		m[attr] = l
	} else {
		m[attr] = nil
	}
}

func asString(v any) string {
	s, _ := v.(string)
	return s
}
