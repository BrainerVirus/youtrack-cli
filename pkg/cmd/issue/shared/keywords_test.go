package shared

import (
	"slices"
	"testing"
)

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

func TestNormalizeSearchNegated(t *testing.T) {
	cases := []struct {
		name, in, want string
		changed        bool
	}{
		{"given -for: me, it writes -Assignee: me", "-for: me", "-Assignee: me", true},
		{"given a negated term after others, it keeps the minus", "#Unresolved -for: jroe", "#Unresolved -Assignee: jroe", true},
		{"given a negated term in parentheses, it rewrites it", "(-for: me)", "(-Assignee: me)", true},
		{"given -for: inside braces, it leaves it", "summary: {-for: me}", "summary: {-for: me}", false},
		{"given -for: inside quotes, it leaves it", `"-for: me"`, `"-for: me"`, false},
		{"given a word ending in -for:, it stays", "x-for: me", "x-for: me", false},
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

func TestCommandRewrites(t *testing.T) {
	cases := []struct {
		name, in string
		want     []string
	}{
		{"given for me, it writes Assignee me", "for me", []string{"Assignee me"}},
		{"given in <project>, it writes Project <project>", "in ZLP", []string{"Project ZLP"}},
		{
			"given a value that starts with In, the for rewrite comes before any in rewrite",
			"State In Progress for me",
			[]string{"State In Progress Assignee me", "State Project Progress for me", "State Project Progress Assignee me"},
		},
		{
			"given for and in, it tries for alone, in alone, then both",
			"for jroe in OPS",
			[]string{"Assignee jroe in OPS", "for jroe Project OPS", "Assignee jroe Project OPS"},
		},
		{
			"given two ins, it tries each alone, first to last, before both",
			"State In Progress in OPS",
			[]string{"State Project Progress in OPS", "State In Progress Project OPS", "State Project Progress Project OPS"},
		},
		{"given any case, it rewrites", "FOR jroe", []string{"Assignee jroe"}},
		{"given for with no value, there is nothing to try", "State Fixed for", nil},
		{"given a braced value, it never rewrites inside it", "Subsystem {in for}", nil},
		{"given a quoted value, it never rewrites inside it", `tag "for me"`, nil},
		{"given words that only contain for or in, there is nothing to try", "tag inbox format", nil},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := CommandRewrites(c.in); !slices.Equal(got, c.want) {
				t.Errorf("CommandRewrites(%q) =\n%q\nwant\n%q", c.in, got, c.want)
			}
		})
	}
}

func TestCommandRewritesBounded(t *testing.T) {
	t.Run("given many keywords, it tries every for, every in, then all, not every combination", func(t *testing.T) {
		got := CommandRewrites("for a for b in C in D in E")
		want := []string{"Assignee a Assignee b in C in D in E", "for a for b Project C Project D Project E", "Assignee a Assignee b Project C Project D Project E"}
		if !slices.Equal(got, want) {
			t.Errorf("got %q, want %q", got, want)
		}
	})
}
