package cmdutil

import (
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
)

// guess maps a command path agents guess (relative to the root, as typed) to
// the real one. A guess with exact set is a whole command line to suggest as
// is; otherwise the words typed after the guess keep resolving under to
// (`comments list` -> `issue comment list`).
type guess struct {
	to    string
	exact bool
}

// guesses are the verb layouts agents tried that do not exist (retro A, the
// skill bench) and the gh/glab habits nearest to them. They are suggestions,
// never aliases: running a guessed path still fails, so agents learn the real
// one. Typos ("issu", "work-items") need no entry: cobra's suggestions find
// them.
var guesses = map[string]guess{
	"comment":       {to: "issue comment"},
	"comments":      {to: "issue comment"},
	"time":          {to: "work-item"},
	"times":         {to: "work-item"},
	"timetrack":     {to: "work-item"},
	"timetracking":  {to: "work-item"},
	"time-tracking": {to: "work-item"},
	"spent-time":    {to: "work-item"},
	"worklog":       {to: "work-item"},
	"worklogs":      {to: "work-item"},
	"log":           {to: "work-item add"},
	"login":         {to: "auth login"},
	"logout":        {to: "auth logout"},
	"whoami":        {to: "auth status"},
	"search":        {to: "issue list"},
	"project list":  {to: "api /admin/projects --fields shortName,name --paginate", exact: true},
	"project ls":    {to: "api /admin/projects --fields shortName,name --paginate", exact: true},
	"issue search":  {to: "issue list"},
	"issue find":    {to: "issue list"},
	"issue ls":      {to: "issue list"},
	"issue show":    {to: "issue view"},
	"issue get":     {to: "issue view"},
	"issue new":     {to: "issue create"},
	"issue update":  {to: "issue edit"},
	"issue rm":      {to: "issue delete"},
	"issue history": {to: "issue activities"},
	"issue time":    {to: "work-item"},
	"work-item log": {to: "work-item add"},
	"work-item ls":  {to: "work-item list"},
	"work-item rm":  {to: "work-item delete"},
	"tag ls":        {to: "tag list"},
	"query ls":      {to: "query list"},
	"auth whoami":   {to: "auth status"},
}

// FlagError turns a flag parse error into a usage error. An unknown flag
// suggests close ones; on a command group, an unknown flag after an unknown
// command (`ytrack comment add APP-1 --body x`) reports the command, the
// first mistake.
func FlagError(c *cobra.Command, err error) error {
	if words := c.Flags().Args(); len(words) > 0 && isGroup(c) {
		return SubcommandArgs(c, words)
	}
	u := &clierr.Usage{Err: err}
	if nf, ok := errors.AsType[*pflag.NotExistError](err); ok && nf.GetSpecifiedShortnames() == "" {
		if g, ok := c.Annotations[flagGuessKey+nf.GetSpecifiedName()]; ok {
			u.Suggest = strings.Split(g, "\n")
			return u
		}
		for _, name := range nearFlags(c, nf.GetSpecifiedName()) {
			u.Suggest = append(u.Suggest, "--"+name)
		}
	}
	return u
}

const flagGuessKey = "flag-guess:"

// GuessFlag makes the unknown flag --name on cmd suggest the given flags or
// command lines instead of the flags close to it: a flag agents guess for
// this command (`issue view --limit`). Like the command guesses, it is a
// suggestion, never an alias.
func GuessFlag(cmd *cobra.Command, name string, suggest ...string) {
	if cmd.Annotations == nil {
		cmd.Annotations = map[string]string{}
	}
	cmd.Annotations[flagGuessKey+name] = strings.Join(suggest, "\n")
}

// isGroup reports whether cmd only holds subcommands: the root, or a group
// that runs GroupRunE (no Args of its own).
func isGroup(cmd *cobra.Command) bool {
	return cmd.HasSubCommands() && (cmd.Args == nil || !cmd.HasParent())
}

// SubcommandArgs rejects a word where cmd expects a subcommand, as a usage
// error that suggests the commands it was probably after.
func SubcommandArgs(cmd *cobra.Command, args []string) error {
	if len(args) == 0 {
		return nil
	}
	return &clierr.Usage{
		Err:     fmt.Errorf("unknown command %q for %q", args[0], cmd.CommandPath()),
		Suggest: SuggestCommands(cmd, args),
	}
}

// SuggestCommands returns up to three command lines the user probably meant
// by typing words after cmd, best first: a known guess, else cobra's
// suggestions (typos, prefixes, SuggestFor), each followed down by the words
// after it while they name subcommands.
func SuggestCommands(cmd *cobra.Command, words []string) []string {
	if len(words) == 0 {
		return nil
	}
	root := cmd.Root()
	at := strings.Fields(cmd.CommandPath())[1:]
	var starts [][]string
	if g, ok := guesses[strings.Join(append(slices.Clone(at), words[0]), " ")]; ok {
		if g.exact {
			return []string{root.Name() + " " + g.to}
		}
		starts = append(starts, strings.Fields(g.to)) // curated: no look-alikes
	} else {
		for _, s := range suggestionsFor(cmd, words[0]) {
			starts = append(starts, append(slices.Clone(at), s))
		}
	}
	var out []string
	for _, path := range starts {
		line := follow(root, path, words[1:])
		if line != "" && !slices.Contains(out, line) {
			out = append(out, line)
		}
		if len(out) == 3 {
			break
		}
	}
	return out
}

// follow walks words down from path, through known guesses, subcommands and
// cobra's suggestions, and returns the command line it reaches, or "" when
// path is not a command.
func follow(root *cobra.Command, path, words []string) string {
	for _, w := range words {
		if g, ok := guesses[strings.Join(append(slices.Clone(path), w), " ")]; ok {
			if g.exact {
				return root.Name() + " " + g.to
			}
			path = strings.Fields(g.to)
			continue
		}
		c := find(root, path)
		if c == nil {
			return ""
		}
		if sub := child(c, w); sub != nil {
			path = append(path, sub.Name())
			continue
		}
		if s := suggestionsFor(c, w); len(s) > 0 {
			path = append(path, s[0])
			continue
		}
		break // an argument, or nothing close
	}
	if find(root, path) == nil {
		return ""
	}
	return strings.Join(append([]string{root.Name()}, path...), " ")
}

// suggestionsFor is cobra's suggestions for a typed subcommand name: names
// a few edits away or starting with it, and SuggestFor entries. It applies
// cobra's default distance, which cobra sets only on its own error path.
func suggestionsFor(cmd *cobra.Command, typed string) []string {
	if cmd.SuggestionsMinimumDistance <= 0 {
		cmd.SuggestionsMinimumDistance = 2
	}
	return cmd.SuggestionsFor(typed)
}

// find returns the command at path under root, or nil.
func find(root *cobra.Command, path []string) *cobra.Command {
	c := root
	for _, name := range path {
		if c = child(c, name); c == nil {
			return nil
		}
	}
	return c
}

// child returns cmd's available subcommand named or aliased name, or nil.
func child(cmd *cobra.Command, name string) *cobra.Command {
	for _, c := range cmd.Commands() {
		if c.IsAvailableCommand() && (c.Name() == name || c.HasAlias(name)) {
			return c
		}
	}
	return nil
}

// nearFlags returns up to three of cmd's flags that start with name (two
// letters or more), contain it or are contained in it (three or more), or
// are a few edits from it (one edit per three letters, at most two), so a
// one-letter guess matches nothing.
func nearFlags(cmd *cobra.Command, name string) []string {
	var near []string
	cmd.Flags().VisitAll(func(fl *pflag.Flag) {
		if fl.Hidden || len(near) == 3 {
			return
		}
		n := fl.Name
		edits := min(len(name), len(n)) / 3
		if (len(name) >= 2 && strings.HasPrefix(n, name)) ||
			(len(name) >= 3 && strings.Contains(n, name)) ||
			(len(n) >= 3 && strings.Contains(name, n)) ||
			(edits > 0 && editDistance(n, name) <= min(edits, 2)) {
			near = append(near, n)
		}
	})
	return near
}

// editDistance is the optimal string alignment distance between a and b:
// Levenshtein, plus a swap of two adjacent letters as one edit (--hots).
func editDistance(a, b string) int {
	d := make([][]int, len(a)+1)
	for i := range d {
		d[i] = make([]int, len(b)+1)
		d[i][0] = i
	}
	for j := range d[0] {
		d[0][j] = j
	}
	for i := 1; i <= len(a); i++ {
		for j := 1; j <= len(b); j++ {
			cost := 1
			if a[i-1] == b[j-1] {
				cost = 0
			}
			d[i][j] = min(d[i-1][j]+1, d[i][j-1]+1, d[i-1][j-1]+cost)
			if i > 1 && j > 1 && a[i-1] == b[j-2] && a[i-2] == b[j-1] {
				d[i][j] = min(d[i][j], d[i-2][j-2]+1)
			}
		}
	}
	return d[len(a)][len(b)]
}
