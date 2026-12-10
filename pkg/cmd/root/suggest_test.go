package root_test

import (
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// Agents guess a verb layout that does not exist (retro A: `comments list`,
// `comment add`, `time`, `project list`); the error names the real command,
// so one retry fixes it instead of a round of --help lookups.
func TestUnknownCommandsNameTheRealOne(t *testing.T) {
	for _, tc := range []struct {
		args []string
		want string
	}{
		{[]string{"comments", "list", "APP-1"}, "did you mean 'ytrack issue comment list'?"},
		{[]string{"comment", "add", "APP-1", "--body", "x"}, "did you mean 'ytrack issue comment add'?"},
		{[]string{"comment", "list", "APP-1"}, "did you mean 'ytrack issue comment list'?"},
		{[]string{"comment", "APP-1"}, "did you mean 'ytrack issue comment'?"},
		{[]string{"time"}, "did you mean 'ytrack work-item'?"},
		{[]string{"time", "add", "APP-1", "1h"}, "did you mean 'ytrack work-item add'?"},
		{[]string{"timetrack", "list", "APP-1"}, "did you mean 'ytrack work-item list'?"},
		{[]string{"log", "APP-1", "1h"}, "did you mean 'ytrack work-item add'?"},
		{[]string{"project", "list"}, "did you mean 'ytrack api /admin/projects --fields shortName,name --paginate'?"},
		{[]string{"projects", "list"}, "did you mean 'ytrack api /admin/projects --fields shortName,name --paginate'?"},
		{[]string{"issue", "comments", "list", "APP-1"}, "did you mean 'ytrack issue comment list'?"},
		{[]string{"issue", "search", "#Unresolved"}, "did you mean 'ytrack issue list'?"},
		{[]string{"issue", "show", "APP-1"}, "did you mean 'ytrack issue view'?"},
		{[]string{"work-item", "log", "APP-1", "1h"}, "did you mean 'ytrack work-item add'?"},
		{[]string{"issu", "list"}, "did you mean 'ytrack issue list'?"},
		{[]string{"login"}, "did you mean 'ytrack auth login'?"},
	} {
		t.Run("given ytrack "+strings.Join(tc.args, " ")+", it names the real command", func(t *testing.T) {
			env := cmdtest.New(t)
			if code := env.Run(tc.args...); !env.IsUsageError(code) {
				t.Fatalf("exit %d, want a usage error (1); stderr: %s", code, env.Stderr)
			}
			if !strings.Contains(env.Stderr.String(), tc.want) {
				t.Errorf("stderr %q lacks %q", env.Stderr, tc.want)
			}
			if env.Stdout.Len() != 0 {
				t.Errorf("stdout = %q", env.Stdout)
			}
		})
	}

	for _, args := range [][]string{{"zzzzqq"}, {"issue", "zzzzqq"}, {"APP-123"}} {
		t.Run("given ytrack "+strings.Join(args, " ")+", it adds no guess", func(t *testing.T) {
			env := cmdtest.New(t)
			if code := env.Run(args...); !env.IsUsageError(code) {
				t.Fatalf("exit %d, want a usage error; stderr: %s", code, env.Stderr)
			}
			if strings.Contains(strings.ToLower(env.Stderr.String()), "did you mean") {
				t.Errorf("stderr %q guesses", env.Stderr)
			}
		})
	}
}

func TestHelpForAnUnknownTopicNamesTheRealCommand(t *testing.T) {
	env := cmdtest.New(t)
	if code := env.Run("help", "comments"); code != 0 {
		t.Fatalf("exit %d, want 0 as before; stderr: %s", code, env.Stderr)
	}
	out := env.Stdout.String() + env.Stderr.String()
	for _, want := range []string{"Unknown help topic", "did you mean 'ytrack issue comment'?", "Usage:\n  ytrack [command]\n"} {
		if !strings.Contains(out, want) {
			t.Errorf("output %q lacks %q", out, want)
		}
	}
}

func TestTheFirstMistakeIsReported(t *testing.T) {
	for _, tc := range []struct {
		args []string
		want string
	}{
		{[]string{"comment", "add", "APP-1", "--body", "x"}, `unknown command "comment" for "ytrack"`},
		{[]string{"issue", "comment", "APP-1", "--bogus"}, "unknown flag: --bogus"},
		{[]string{"--bogus"}, "unknown flag: --bogus"},
		{[]string{"issue", "--bogus"}, "unknown flag: --bogus"},
	} {
		t.Run("given ytrack "+strings.Join(tc.args, " ")+", it reports "+tc.want, func(t *testing.T) {
			env := cmdtest.New(t)
			if code := env.Run(tc.args...); !env.IsUsageError(code) {
				t.Fatalf("exit %d, want a usage error; stderr: %s", code, env.Stderr)
			}
			if !strings.Contains(env.Stderr.String(), tc.want) {
				t.Errorf("stderr %q lacks %q", env.Stderr, tc.want)
			}
		})
	}
}

func TestUnknownCommandErrorFormat(t *testing.T) {
	env := cmdtest.New(t)
	env.Run("comments", "list", "APP-1")
	want := "ytrack: unknown command \"comments\" for \"ytrack\"\n" +
		"did you mean 'ytrack issue comment list'?\n" +
		"Run 'ytrack --help' for usage.\n"
	if got := env.Stderr.String(); got != want {
		t.Errorf("stderr =\n%s\nwant\n%s", got, want)
	}
}
