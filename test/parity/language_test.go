package parity

import (
	"strings"
	"testing"
)

// TestParityLanguage runs commands on an English and on a Spanish instance.
// Beyond being the same in both builds, what they print must not depend on
// the language.
func TestParityLanguage(t *testing.T) {
	t.Parallel()
	b := builds(t)
	l := newLab(t)
	seed := func(l *lab) {
		l.a.SeedSampleWorkItems()
		l.a.SeedEveryActivity()
		linked(l)
		period := map[string]any{"$type": "PeriodValue", "id": "P1W2DT4H30M", "minutes": 3630, "presentation": "1w 2d 4h 30m"}
		l.a.Issues[0]["customFields"] = append(l.a.Issues[0]["customFields"].([]any),
			map[string]any{"$type": "PeriodIssueCustomField", "name": "Plan", "value": period})
	}
	for _, c := range []struct{ line, want string }{
		{"issue activities NSR-41", "\tlinks\tDepends on\t"},
		{"issue activities NSR-41 -c WorkItemDurationCategory,StarCategory", "\t1w\t60h 30m\n"},
		{"issue activities NSR-41 --json category,field,added,removed", `"field":"Phase_2 2026"`},
		{"issue activities NSR-40", "\tfields\tState\t"},
		{"issue view NSR-40", "1w 2d 4h 30m\n"},
		{"issue view NSR-40 --json customFields", `"presentation":"1w 2d 4h 30m"`},
		{"issue list --json customFields", `"presentation":"1w 2d 4h 30m"`},
		{"issue edit NSR-40 -f Estimation=2w_1d_30m --json customFields", `"presentation":"2w 1d 30m"`},
		{"issue link NSR-40 --json type,phrase", `"phrase":"depends on"`},
		{"issue link --list-types", "is required for"},
		{"project fields NSR", "Estimation"},
		{"work-item list NSR-40", "\t1d\t"},
		{"work-item list NSR-40 --json duration", `"presentation":"1h 30m"`},
		{"work-item add NSR-40 -d 26h30m --date 2026-10-07 --json duration", `"presentation":"26h 30m"`},
		{"work-item report --json items,duration", `"duration":"9h 30m"`},
	} {
		t.Run(c.line, func(t *testing.T) {
			english := l.both(t, b, oneHost, seed, words(c.line))
			spanish := l.both(t, b, oneHost, func(l *lab) { seed(l); localized(l) }, words(c.line))
			if english.code != 0 || !strings.Contains(english.stdout, c.want) {
				t.Errorf("exit %d, stdout lacks %q:\n%s%s", english.code, c.want, clip(english.stdout), english.stderr)
			}
			if spanish.stdout != english.stdout || spanish.stderr != english.stderr {
				t.Errorf("on a Spanish instance:\n%s%s\non an English one:\n%s%s", spanish.stdout, spanish.stderr, english.stdout, english.stderr)
			}
		})
	}
}
