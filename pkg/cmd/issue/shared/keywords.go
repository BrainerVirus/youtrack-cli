package shared

import (
	"fmt"
	"io"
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
// other one (where "for:" silently matches nothing). Only a keyword in term
// position changes: never text inside braces or double quotes, nor a word
// that merely ends in "for:". The value, "me" included, is kept as typed.
func NormalizeSearch(q string) (string, bool) {
	return rewrite(q, func(word string) (string, int) {
		for kw, field := range searchKeywords {
			if len(word) >= len(kw) && strings.EqualFold(word[:len(kw)], kw) {
				return field, len(kw)
			}
		}
		return "", 0
	})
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

// NormalizeCommand rewrites the command keywords "for <user>" as "Assignee
// <user>" and "in <project>" as "Project <project>". Only a whole word
// followed by a value changes, never text inside braces or double quotes.
// Callers use it only after YouTrack rejected the command as written, so a
// value that happens to contain these words is never touched on an
// instance that understands it.
func NormalizeCommand(c string) (string, bool) {
	return rewrite(c, func(word string) (string, int) {
		if field, ok := commandKeywords[strings.ToLower(word)]; ok {
			return field, len(word)
		}
		return "", 0
	})
}

// rewrite walks s word by word, outside braces and double quotes, and
// replaces the first n bytes of each word that match says to replace. A
// word starts at the beginning, after a space or after "(". A command
// keyword needs a value after it, so a word with nothing after it stays.
func rewrite(s string, match func(word string) (string, int)) (string, bool) {
	var b strings.Builder
	changed := false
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
			b.WriteByte(c)
			i++
			continue
		}
		end := i
		for end < len(s) && !isSpace(s[end]) && s[end] != '(' && s[end] != ')' {
			end++
		}
		word := s[i:end]
		field, n := match(word)
		if n > 0 && n == len(word) && strings.TrimSpace(s[end:]) == "" {
			n = 0 // a keyword with no value is left for YouTrack to explain
		}
		if n == 0 {
			b.WriteByte(c)
			i++
			continue
		}
		// Only the keyword is consumed: the rest of the word goes through
		// the loop, which keeps track of a brace or quote in it.
		b.WriteString(field)
		changed = true
		i += n
	}
	return b.String(), changed
}

func isSpace(c byte) bool { return c < 0x80 && unicode.IsSpace(rune(c)) }
