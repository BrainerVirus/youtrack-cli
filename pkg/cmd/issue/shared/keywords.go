package shared

import (
	"fmt"
	"io"
	"slices"
	"strings"
	"unicode"
)

// YouTrack translates a few keywords of its search and command languages
// into the instance's language (set in the instance's global settings, not
// the user's profile): on a Spanish instance "for" is "para", and the
// English word is not understood. Field names such as Assignee and Project
// keep working in English on every instance, so ytrack writes the English
// keywords as the field they stand for. See docs/issues.md, "Keywords and
// languages".

// searchKeywords maps a translated search keyword (with its colon) to the
// field term that means the same in every language: "for: me" is
// "Assignee: me".
var searchKeywords = map[string]string{"for:": "Assignee:"}

// commandKeywords maps a translated command keyword to the field that means
// the same in every language: "for jdoe" is "Assignee jdoe" and "in APP"
// moves the issue as "Project APP" does.
var commandKeywords = map[string]string{"for": "Assignee", "in": "Project"}

// NormalizeSearch rewrites the search keyword "for:" as "Assignee:", which
// YouTrack treats the same on an English instance and understands on every
// other one (where "for:" silently matches nothing). A negated "-for:"
// becomes "-Assignee:". Only a keyword in term position changes: never text
// inside braces or double quotes, nor a word that merely ends in "for:".
// The value, "me" included, is kept as typed.
func NormalizeSearch(q string) (string, bool) {
	spans := keywordSpans(q, func(word string) (string, int) {
		neg := strings.HasPrefix(word, "-")
		word = strings.TrimPrefix(word, "-")
		for kw, field := range searchKeywords {
			if len(word) >= len(kw) && strings.EqualFold(word[:len(kw)], kw) {
				if neg {
					return "-" + field, len(kw) + 1
				}
				return field, len(kw)
			}
		}
		return "", 0
	})
	return apply(q, spans), len(spans) > 0
}

// SearchQuery is NormalizeSearch with the note ytrack prints on w when it
// rewrote q, so the change is never hidden.
func SearchQuery(w io.Writer, q string) string {
	out, changed := NormalizeSearch(q)
	if changed {
		fmt.Fprintf(w, "note: searching %q for %q, which YouTrack understands in every language\n", "Assignee:", "for:")
	}
	return out
}

// maxCombined is the most keywords CommandRewrites tries one by one; with
// more, it tries every "for", every "in" and all of them.
const maxCombined = 4

// CommandRewrites returns the ways to write c with the command keywords
// "for <user>" as "Assignee <user>" and "in <project>" as "Project
// <project>", in the order to try them: fewest rewrites first, a "for"
// before an "in", then left to right. So "State In Progress for me" first
// tries "State In Progress Assignee me", and an "In" that starts a value is
// rewritten only when nothing smaller works. Only a whole word followed by
// a value counts, never text inside braces or double quotes. Callers use it
// only after YouTrack rejected the command as written and send the first
// candidate YouTrack parses completely.
func CommandRewrites(c string) []string {
	spans := keywordSpans(c, func(word string) (string, int) {
		if field, ok := commandKeywords[strings.ToLower(word)]; ok {
			return field, len(word)
		}
		return "", 0
	})
	if len(spans) == 0 {
		return nil
	}
	// rank orders the keywords: every "for" (Assignee), then every "in",
	// each left to right.
	rank := make([]int, len(spans))
	for i := range spans {
		for j := range spans {
			if spans[j].field < spans[i].field || spans[j].field == spans[i].field && j < i {
				rank[i]++
			}
		}
	}
	var sets [][]int // each a set of ranks, sorted
	if len(spans) <= maxCombined {
		for mask := 1; mask < 1<<len(spans); mask++ {
			var set []int
			for r := range spans {
				if mask&(1<<r) != 0 {
					set = append(set, r)
				}
			}
			sets = append(sets, set)
		}
		slices.SortStableFunc(sets, func(a, b []int) int {
			if len(a) != len(b) {
				return len(a) - len(b)
			}
			return slices.Compare(a, b)
		})
	} else {
		var fors, ins, all []int
		for i, sp := range spans {
			if sp.field == commandKeywords["for"] {
				fors = append(fors, rank[i])
			} else {
				ins = append(ins, rank[i])
			}
			all = append(all, rank[i])
		}
		slices.Sort(all)
		sets = [][]int{fors, ins, all}
	}
	var out []string
	for _, set := range sets {
		var pick []span
		for i, sp := range spans {
			if slices.Contains(set, rank[i]) {
				pick = append(pick, sp)
			}
		}
		if len(pick) == 0 {
			continue
		}
		if alt := apply(c, pick); !slices.Contains(out, alt) {
			out = append(out, alt)
		}
	}
	return out
}

// span is a keyword at s[start:start+n] to be written as field.
type span struct {
	start, n int
	field    string
}

// apply writes each span's field in place of its keyword; spans are in
// order and do not overlap.
func apply(s string, spans []span) string {
	var b strings.Builder
	at := 0
	for _, sp := range spans {
		b.WriteString(s[at:sp.start])
		b.WriteString(sp.field)
		at = sp.start + sp.n
	}
	b.WriteString(s[at:])
	return b.String()
}

// keywordSpans walks s word by word, outside braces and double quotes, and
// returns the keywords match finds at the start of a word: the field to
// write and how many bytes it replaces. A word starts at the beginning,
// after a space or after "(". A keyword needs a value after it, so a whole
// word with nothing after it is left for YouTrack to explain.
func keywordSpans(s string, match func(word string) (string, int)) []span {
	var spans []span
	depth, quoted := 0, false
	for i := 0; i < len(s); {
		c := s[i]
		switch {
		case quoted:
			quoted = c != '"'
		case c == '"' && depth == 0:
			quoted = true
		case c == '{':
			depth++
		case c == '}' && depth > 0:
			depth--
		}
		atWord := !quoted && depth == 0 && c != '"' && c != '{' && !isSpace(c) && c != '(' &&
			(i == 0 || isSpace(s[i-1]) || s[i-1] == '(')
		if !atWord {
			i++
			continue
		}
		end := i
		for end < len(s) && !isSpace(s[end]) && s[end] != '(' && s[end] != ')' {
			end++
		}
		field, n := match(s[i:end])
		if n > 0 && n == end-i && strings.TrimSpace(s[end:]) == "" {
			n = 0
		}
		if n == 0 {
			i++
			continue
		}
		spans = append(spans, span{start: i, n: n, field: field})
		// Only the keyword is consumed: the rest of the word goes through
		// the loop, which keeps track of a brace or quote in it.
		i += n
	}
	return spans
}

func isSpace(c byte) bool { return c < 0x80 && unicode.IsSpace(rune(c)) }
