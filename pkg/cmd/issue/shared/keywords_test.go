package shared

import "testing"

func TestNormalizeSearch(t *testing.T) {
	cases := []struct {
		name, in, want string
		changed        bool
	}{
		{"given for: me, it writes Assignee: me", "for: me", "Assignee: me", true},
		{"given a login, it keeps the value", "#Unresolved for: jroe sort by: updated", "#Unresolved Assignee: jroe sort by: updated", true},
		{"given any case and no space, it still rewrites", "For:me", "Assignee:me", true},
		{"given parentheses, it rewrites each term", "(for: me or for: jroe)", "(Assignee: me or Assignee: jroe)", true},
		{"given a braced value, it never rewrites inside the braces", "State: {for sale}", "State: {for sale}", false},
		{"given for: inside braces, it leaves it", "summary: {for: me}", "summary: {for: me}", false},
		{"given a quoted phrase, it leaves it", `"for: me" project: APP`, `"for: me" project: APP`, false},
		{"given for without a colon, it is text and stays", "ready for review", "ready for review", false},
		{"given a word ending in for, it stays", "xfor: me", "xfor: me", false},
		{"given Assignee already, nothing changes", "Assignee: me", "Assignee: me", false},
		{"given an unclosed brace, the rest stays", "State: {for: me", "State: {for: me", false},
		{"given a braced value right after the colon, the braces still protect what follows", "for:{John Doe} summary: {x for: y}", "Assignee:{John Doe} summary: {x for: y}", true},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			got, changed := NormalizeSearch(c.in)
			if got != c.want || changed != c.changed {
				t.Errorf("NormalizeSearch(%q) = %q, %v; want %q, %v", c.in, got, changed, c.want, c.changed)
			}
		})
	}
}

func TestNormalizeCommand(t *testing.T) {
	cases := []struct {
		name, in, want string
		changed        bool
	}{
		{"given for me, it writes Assignee me", "for me", "Assignee me", true},
		{"given for after another part, it rewrites only the keyword", "State Fixed for me", "State Fixed Assignee me", true},
		{"given in <project>, it writes Project <project>", "in ZLP", "Project ZLP", true},
		{"given any case, it rewrites", "FOR jroe IN OPS", "Assignee jroe Project OPS", true},
		{"given for with no value, it stays", "State Fixed for", "State Fixed for", false},
		{"given a braced value, it never rewrites inside it", "Subsystem {in for}", "Subsystem {in for}", false},
		{"given a quoted value, it never rewrites inside it", `tag "for me"`, `tag "for me"`, false},
		{"given words that only contain for or in, they stay", "tag inbox format", "tag inbox format", false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			got, changed := NormalizeCommand(c.in)
			if got != c.want || changed != c.changed {
				t.Errorf("NormalizeCommand(%q) = %q, %v; want %q, %v", c.in, got, changed, c.want, c.changed)
			}
		})
	}
}
