package parity

import (
	"strings"
	"testing"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/youtrack-cli/internal/iostreams"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/root"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmdutil"
)

// TestParityHelp asks for the help of every command there is, plain and in
// color, by flag and through `ytrack help`.
func TestParityHelp(t *testing.T) {
	t.Parallel()
	ios, _, _, _ := iostreams.Test()
	var paths []string
	var walk func(c *cobra.Command)
	walk = func(c *cobra.Command) {
		paths = append(paths, strings.TrimSpace(strings.TrimPrefix(c.CommandPath(), "ytrack")))
		for _, sub := range c.Commands() {
			walk(sub)
		}
	}
	cmd := root.NewCmdRoot(&cmdutil.Factory{IOStreams: ios})
	cmd.InitDefaultHelpCmd()
	cmd.InitDefaultCompletionCmd()
	walk(cmd)
	if len(paths) < 50 {
		t.Fatalf("only %d commands", len(paths))
	}
	list := []string{"help nope", "help nope nope", "help isue", "help isue list", "help comment", "help comments list", "help work", "help Issue", "help a`b", "help \u00e9", "help issue nope", "help issue ls", "help -- issue", "help --bogus", "completion nope", "issue help"}
	for _, p := range paths {
		list = append(list, strings.TrimSpace(p+" --help"), strings.TrimSpace("help "+p))
	}
	for _, env := range [][]string{nil, {"CLICOLOR_FORCE=1"}} {
		same(t, list, func(line string) invocation {
			return invocation{url: "http://127.0.0.1:9", env: env, args: strings.Fields(line)}
		})
	}
}
