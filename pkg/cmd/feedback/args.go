package feedback

import (
	"regexp"
	"strings"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"
)

// keptValues are flags whose values say how ytrack was used, not what it
// was used on: JSON field lists, counts and fixed choices.
var keptValues = map[string]bool{
	"json": true, "limit": true, "comments-limit": true, "category": true,
	"kind": true,
}

var numberRe = regexp.MustCompile(`^[0-9]+$`)

// scrubCommand rewrites a ytrack command line for a public issue: it keeps
// the command and flag names, the values of keptValues flags and numbers,
// and turns every other argument into <PROJ-N> (an issue ID), <value> (a
// flag's value) or <arg>.
func scrubCommand(root *cobra.Command, line string) string {
	words := splitWords(line)
	if len(words) > 0 && (words[0] == "ytrack" || strings.HasSuffix(words[0], "/ytrack") || strings.HasSuffix(words[0], `\ytrack.exe`)) {
		words = words[1:]
	}
	out := []string{"ytrack"}
	cmd := root
	positionals := false // a positional argument ends the command path
	for i := 0; i < len(words); i++ {
		w := words[i]
		if w == "--" {
			out = append(out, w)
			for range words[i+1:] {
				out = append(out, "<arg>")
			}
			break
		}
		if !strings.HasPrefix(w, "-") || w == "-" {
			if next := findSub(cmd, w); next != nil && !positionals {
				out = append(out, next.Name())
				cmd = next
				continue
			}
			positionals = true
			out = append(out, positional(w))
			continue
		}
		name, value, hasValue := strings.Cut(w, "=")
		fl := lookup(cmd, name)
		switch {
		case fl == nil && hasValue:
			out = append(out, "<flag>=<value>")
		case fl == nil:
			out = append(out, "<flag>")
		case hasValue:
			out = append(out, name+"="+flagValue(fl, value))
		default:
			out = append(out, name)
			if fl.Value.Type() != "bool" && fl.NoOptDefVal == "" && i+1 < len(words) {
				i++
				out = append(out, flagValue(fl, words[i]))
			}
		}
	}
	return strings.Join(out, " ")
}

func findSub(cmd *cobra.Command, name string) *cobra.Command {
	for _, c := range cmd.Commands() {
		if c.Name() == name || c.HasAlias(name) {
			return c
		}
	}
	return nil
}

// lookup finds the flag w (--name or -x) on cmd or as a persistent flag of
// cmd or a parent.
func lookup(cmd *cobra.Command, w string) *pflag.Flag {
	name, long := strings.CutPrefix(w, "--")
	if !long {
		name = strings.TrimPrefix(w, "-")
		if len(name) != 1 {
			return nil
		}
	}
	for c := cmd; c != nil; c = c.Parent() {
		for _, fs := range []*pflag.FlagSet{c.Flags(), c.PersistentFlags()} {
			var fl *pflag.Flag
			if long {
				fl = fs.Lookup(name)
			} else {
				fl = fs.ShorthandLookup(name)
			}
			if fl != nil {
				return fl
			}
		}
	}
	return nil
}

func flagValue(fl *pflag.Flag, v string) string {
	if keptValues[fl.Name] || numberRe.MatchString(v) || fl.Value.Type() == "bool" {
		if fl.Name == "json" && strings.ContainsAny(v, "/\\:@") {
			return "<value>"
		}
		return v
	}
	return "<value>"
}

func positional(w string) string {
	if issueIDRe().MatchString(w) && issueIDRe().FindString(w) == w {
		return "<PROJ-N>"
	}
	return "<arg>"
}

// splitWords splits a command line like a POSIX shell would for simple
// cases: blanks separate words, '…' and "…" group them, \ escapes the next
// character outside single quotes.
func splitWords(line string) []string {
	var words []string
	var b strings.Builder
	inWord := false
	var quote rune
	escaped := false
	for _, r := range line {
		switch {
		case escaped:
			b.WriteRune(r)
			escaped = false
		case quote != 0:
			switch {
			case r == quote:
				quote = 0
			case r == '\\' && quote == '"':
				escaped = true
			default:
				b.WriteRune(r)
			}
		case r == '\'' || r == '"':
			quote, inWord = r, true
		case r == '\\':
			escaped, inWord = true, true
		case r == ' ' || r == '\t' || r == '\n':
			if inWord {
				words = append(words, b.String())
				b.Reset()
				inWord = false
			}
		default:
			b.WriteRune(r)
			inWord = true
		}
	}
	if inWord {
		words = append(words, b.String())
	}
	return words
}
