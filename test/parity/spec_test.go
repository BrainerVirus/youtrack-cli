package parity

import (
	"bytes"
	"encoding/json"
	"fmt"
	"maps"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/root"
)

type specFlag struct {
	Name    string `json:"name"`
	Short   string `json:"short"`
	Type    string `json:"type"`
	Default string `json:"def"`
	NoOpt   string `json:"no_opt"`
	Hidden  bool   `json:"hidden"`
}

type specCmd struct {
	Path     string            `json:"path"`
	Aliases  []string          `json:"aliases"`
	Suggest  []string          `json:"suggest_for"`
	Short    string            `json:"short"`
	Hidden   bool              `json:"hidden"`
	Runnable bool              `json:"runnable"`
	Args     [2]*int           `json:"args"` // fewest and most accepted; null for no limit
	Subs     []string          `json:"subs"`
	Flags    []specFlag        `json:"flags"`
	Notes    map[string]string `json:"notes"`
	Help     string            `json:"help"`
}

// TestWriteSpec writes the Go command tree (flags, aliases and rendered help)
// to the Rust file named by PARITY_SPEC, so both CLIs share one definition.
func TestWriteSpec(t *testing.T) {
	out := os.Getenv("PARITY_SPEC")
	if out == "" {
		t.Skip("set PARITY_SPEC=<file> to write the command spec")
	}
	env := cmdtest.New(t)
	r := root.NewCmdRoot(env.Factory)
	r.InitDefaultHelpCmd()
	r.InitDefaultCompletionCmd()
	all := map[string]json.RawMessage{}
	n := 0
	var walk func(c *cobra.Command)
	walk = func(c *cobra.Command) {
		c.InitDefaultHelpFlag()
		c.InitDefaultVersionFlag()
		s := specCmd{
			Path: strings.TrimSpace(strings.TrimPrefix(c.CommandPath(), "ytrack")), Aliases: append([]string{}, c.Aliases...),
			Suggest: append([]string{}, c.SuggestFor...), Short: c.Short, Hidden: c.Hidden, Runnable: c.Runnable(),
			Args: acceptedArgs(t, c),
			Subs: []string{}, Flags: []specFlag{}, Notes: map[string]string{},
		}
		for k, v := range c.Annotations {
			s.Notes[k] = v
		}
		for _, sub := range c.Commands() {
			s.Subs = append(s.Subs, sub.Name())
		}
		_ = c.InheritedFlags() // merges the persistent flags into Flags
		c.Flags().VisitAll(func(f *pflag.Flag) {
			s.Flags = append(s.Flags, specFlag{f.Name, f.Shorthand, f.Value.Type(), f.DefValue, f.NoOptDefVal, f.Hidden})
		})
		var help bytes.Buffer
		c.SetOut(&help)
		_ = c.Help()
		s.Help = help.String()
		j, err := json.Marshal(s)
		if err != nil {
			t.Fatal(err)
		}
		if strings.Contains(string(j), `"###`) {
			t.Fatalf("%s: the raw string delimiter appears in the spec", s.Path)
		}
		all[s.Path] = j
		n++
		for _, sub := range c.Commands() {
			walk(sub)
		}
	}
	walk(r)
	if err := os.WriteFile(out, []byte(rustSpec(all)), 0o600); err != nil {
		t.Fatal(err)
	}
	fmt.Printf("%d commands\n", n)
}

// acceptedArgs finds how many arguments c accepts by asking its Args function.
func acceptedArgs(t *testing.T, c *cobra.Command) [2]*int {
	t.Helper()
	const most = 12
	least, last := -1, -1
	for n := range most + 1 {
		if c.ValidateArgs(slices.Repeat([]string{"x"}, n)) != nil {
			continue
		}
		if least < 0 {
			least = n
		} else if last != n-1 {
			t.Fatalf("%s accepts %d and %d arguments but not the counts between", c.CommandPath(), last, n)
		}
		last = n
	}
	if least < 0 {
		// Only the root, which always takes a command.
		least, last = most+1, most+1
	}
	if last == most {
		return [2]*int{&least, nil}
	}
	return [2]*int{&least, &last}
}

// rustSpec is the table as a Rust function.
func rustSpec(all map[string]json.RawMessage) string {
	var b strings.Builder
	b.WriteString("//! Generated from the Go command tree by test/parity/spec_test.go. Do not edit.\n\n")
	b.WriteString("/// The JSON definition of the command at `path` (\"\" is the root).\npub fn spec_json(path: &str) -> Option<&'static str> {\n    Some(match path {\n")
	for _, path := range slices.Sorted(maps.Keys(all)) {
		fmt.Fprintf(&b, "        %q => r###\"%s\"###,\n", path, all[path])
	}
	b.WriteString("        _ => return None,\n    })\n}\n")
	return b.String()
}
