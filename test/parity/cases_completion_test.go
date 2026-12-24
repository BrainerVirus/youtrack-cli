package parity

import (
	"bufio"
	"bytes"
	"context"
	"fmt"
	"maps"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
	"github.com/BrainerVirus/youtrack-cli/pkg/cmd/root"
)

// completionCases are the parity cases of `ytrack completion` and of the
// requests its scripts send.
var completionCases = slices.Concat(scriptCases(), [][]string{
	{"completion"},
	{"completion", "--help"},
	{"completion", "bash", "--help"},
	{"completion", "bash", "extra"},
	{"completion", "zsh", "--bogus"},
	{"__complete"},
	{"__completeNoDesc"},
}, requests(
	// Commands.
	"", "i", "x", "issue ", "issue l", "issue comment ", "work-item ", "workitem l", "auth ", "auth paths ",
	"auth paths --add x ", "completion ", "skill ", "help ", "help iss", "help issue ", "help issue comment e", "help nope ", "help issue list ",
	"--host x ", "--no-color issue ", "--no-color=false is", "--debug", "--debug ", "nope ", "issue nope ", "--help ", "--help issue ", "-h ", "--version ", "issue --help ", "-- ", "issue -- ", "version ", "version x",
	// Flags.
	"-", "--", "--h", "issue -", "issue list -", "issue list --", "issue list --l", "issue list -L", "issue list -L 5 -", "issue list -L5 --",
	"issue list --json id --", "issue list --all --a", "issue list --host x --h", "issue create --", "issue create --field x --f", "issue view --comments --c",
	"upgrade --", "upgrade --check --", "upgrade --auto --", "upgrade --version x --", "upgrade --refresh --", "issue list -- --", "issue list -- -", "issue list x --q",
	"issue list --help --", "auth paths --", "api -", "skill list --",
	// Flag values.
	"issue list --json ", "issue list --json s", "issue list --json=S", "issue list --json id,s", "issue list --json id,", "issue list --json=id,summary,PR", "issue list --json zz",
	"issue list --limit ", "issue list --limit=", "issue list -L", "issue list -L=", "issue list -aL ", "issue list --all ", "issue list --all=", "issue list --bogus ", "issue list --bogus=", "issue list -Z ", "issue list -- --json ",
	"issue activities --category ", "issue activities -c ", "issue activities -c=f", "issue activities APP-1 --category fields,c", "issue history --category ", "skill list --json ", "skill install --dir ", "--host ", "--host=a",
	// Bad flags before the word.
	"issue list --limit x ", "issue list --debug=maybe ", "issue list --bogus x ", "issue list -Zx ", "issue --bogus x", "issue list --limit x -", "issue list --=x ", "issue list ---x a",
	// Issues and projects.
	"issue view ", "issue view n", "issue view NSR-", "issue view nsr-1", "issue view zz", "issue view 'a b-", "issue view -x", "issue view NSR-1 ", "issue view --comments ", "issue view --json id ",
	"issue link ", "issue link NSR-1 ", "issue link NSR-1 relates NSR-", "issue command NSR-1 N", "issue unlink NSR-1 x ", "issue attach ", "issue attach NSR-1 ", "issue comment ", "issue comment N", "issue comment list ", "issue comment edit NSR-1 ",
	"issue watch ", "issue vote ", "issue edit ", "issue delete ", "issue download ", "issue attachments ", "issue watchers ", "issue activities ", "issue list ", "issue create ", "issue count ",
	"work-item add ", "work-item list ", "work-item list NSR-1 ", "work-item edit ", "work-item edit NSR-1 ", "work-item delete ", "work-item report ",
	"issue list --project ", "issue list --project n", "issue list -p ", "issue list --project=N", "issue create --project ", "issue create -p zz", "work-item report --project ", "issue edit --project ", "issue view -- ", "issue view -- N",
))

func scriptCases() [][]string {
	var out [][]string
	for _, shell := range []string{"bash", "zsh", "fish", "powershell"} {
		out = append(out, []string{"completion", shell}, []string{"completion", shell, "--no-descriptions"}, []string{"completion", shell, "--no-descriptions=false"})
	}
	return out
}

// requests turns command lines, whose last word (maybe empty) is the one
// being completed, into what the scripts run. ' joins words with spaces.
func requests(lines ...string) [][]string {
	out := make([][]string, len(lines))
	for i, l := range lines {
		head, last, quoted := strings.Cut(l, "'")
		words := strings.Split(head, " ")
		if quoted {
			words[len(words)-1] = last
		}
		out[i] = append([]string{"__complete"}, words...)
	}
	return append(out, []string{"__completeNoDesc", "issue", "view", ""}, []string{"__completeNoDesc", "issue", "list", "-"}, []string{"__completeNoDesc", "is"})
}

const completionData = "../../rust/src/completion/data.txt"

// TestCompletionData checks that the Rust build's completion data is what the
// Go command tree says; PARITY_COMPLETION=1 writes it. One line per fact:
//
//	usage <flag> <text>            a flag's usual description
//	usage <flag> <text> <command>  its description in one command
//	exclusive <command> <flags>    flags of which only one may be given
//	args <command> <n0> <n1> <n2>  what completes its 1st, 2nd and later arguments:
//	                               issues, or a directive
//	value <command> <flag> <what>  projects, or fixed values
func TestCompletionData(t *testing.T) {
	want := completionFacts(t)
	if os.Getenv("PARITY_COMPLETION") != "" {
		if err := os.WriteFile(completionData, []byte(want), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got, err := os.ReadFile(completionData)
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != want {
		t.Errorf("%s is out of date: run PARITY_COMPLETION=1 go test -run '^TestCompletionData$' ./test/parity", completionData)
	}
}

func completionFacts(t *testing.T) string {
	t.Helper()
	env := cmdtest.New(t)
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	yt.SeedSampleProjects()
	t.Setenv("YTRACK_HOST", yt.URL())
	t.Setenv("YTRACK_TOKEN", yt.Token)
	r := root.NewCmdRoot(env.Factory)
	r.InitDefaultHelpCmd()
	r.InitDefaultCompletionCmd()
	usages := map[string]map[string][]string{} // flag, text, commands
	var facts []string
	add := func(words ...string) {
		for _, w := range words {
			if strings.ContainsAny(w, "\t\n") {
				t.Fatalf("%q does not fit on a line", words)
			}
		}
		facts = append(facts, strings.Join(words, "\t"))
	}
	var walk func(c *cobra.Command)
	walk = func(c *cobra.Command) {
		c.SetContext(t.Context())
		c.InitDefaultHelpFlag()
		c.InitDefaultVersionFlag()
		_ = c.InheritedFlags() // merges the persistent flags into Flags
		path := strings.TrimSpace(strings.TrimPrefix(c.CommandPath(), "ytrack"))
		groups := map[string]bool{}
		c.Flags().VisitAll(func(f *pflag.Flag) {
			if f.Usage != "help for "+c.Name() {
				if usages[f.Name] == nil {
					usages[f.Name] = map[string][]string{}
				}
				usages[f.Name][f.Usage] = append(usages[f.Name][f.Usage], path)
			}
			for name, values := range f.Annotations {
				switch name {
				case "cobra_annotation_mutually_exclusive":
					for _, v := range values {
						groups[v] = true
					}
				case cobra.FlagSetByCobraAnnotation:
				default:
					t.Fatalf("%s --%s: the port does not know the annotation %s", path, f.Name, name)
				}
			}
			if complete, ok := c.GetFlagCompletionFunc(f.Name); ok {
				if v := flagValues(t, c, f.Name, complete); v != "" {
					add("value", path, f.Name, v)
				}
			}
		})
		for _, g := range slices.Sorted(maps.Keys(groups)) {
			add("exclusive", path, g)
		}
		if c.ValidArgsFunction != nil && c.Name() != "help" {
			kinds := []string{"args", path}
			for n := range 3 {
				found, directive := c.ValidArgsFunction(c, slices.Repeat([]string{"NSR-1"}, n), "")
				if len(found) > 0 {
					kinds = append(kinds, "issues")
				} else {
					kinds = append(kinds, fmt.Sprint(int(directive)))
				}
			}
			add(kinds...)
		}
		if len(c.ValidArgs) > 0 {
			t.Fatalf("%s: the port does not know ValidArgs", path)
		}
		for _, sub := range c.Commands() {
			walk(sub)
		}
	}
	walk(r)
	for name, texts := range usages {
		byUse := slices.SortedFunc(maps.Keys(texts), func(a, b string) int {
			if d := len(texts[b]) - len(texts[a]); d != 0 {
				return d
			}
			return strings.Compare(a, b)
		})
		add("usage", name, byUse[0])
		for _, text := range byUse[1:] {
			for _, path := range texts[text] {
				add("usage", name, text, path)
			}
		}
	}
	slices.Sort(facts)
	return strings.Join(facts, "\n") + "\n"
}

func flagValues(t *testing.T, c *cobra.Command, name string, complete cobra.CompletionFunc) string {
	t.Helper()
	found, directive := complete(c, nil, "")
	switch {
	case directive == cobra.ShellCompDirectiveNoSpace && slices.Equal(found, strings.Split(c.Annotations["help:json-fields"], ",")):
		return "" // the command spec has the fields
	case directive == cobra.ShellCompDirectiveNoFileComp && len(found) > 0 && strings.Contains(found[0], "\t"):
		return "projects"
	case directive == cobra.ShellCompDirectiveNoFileComp && len(found) > 0:
		return strings.Join(found, ",")
	}
	t.Fatalf("%s --%s: the port does not know this completion", c.CommandPath(), name)
	return ""
}

// complete runs one request in an environment of its own and says how long
// the answer took.
func complete(t *testing.T, bin string, env, words []string) (outcome, time.Duration) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, words...)
	home := t.TempDir()
	cmd.Dir = home
	cmd.Env = append([]string{
		"HOME=" + home, "TZ=UTC", "YTRACK_NO_UPDATE_NOTIFIER=1",
		"DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus", "XDG_RUNTIME_DIR=" + home,
	}, env...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	started := time.Now()
	_ = cmd.Run()
	took := time.Since(started)
	var left []string
	_ = filepath.WalkDir(home, func(p string, _ os.DirEntry, _ error) error {
		left = append(left, strings.TrimPrefix(p, home))
		return nil
	})
	return outcome{stdout: stdout.String(), stderr: stderr.String(), code: cmd.ProcessState.ExitCode(), requests: left}, took
}

// TestCompletionWithoutAnswer asks for issues and projects where there is no
// login or no server that answers: nothing is suggested, within the limit.
func TestCompletionWithoutAnswer(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	silent, err := (&net.ListenConfig{}).Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = silent.Close() }) // not defer: the parallel subtests outlive this function
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	const token = "YTRACK_TOKEN=perm-wrong"
	for name, bin := range ports {
		for what, env := range map[string][]string{
			"no login":          nil,
			"no token":          {"YTRACK_HOST=acme.example"},
			"a bad host":        {"YTRACK_HOST=ftp://x", token},
			"a refused token":   {"YTRACK_HOST=" + yt.URL(), token},
			"nobody listening":  {"YTRACK_HOST=http://127.0.0.1:1", token},
			"no such name":      {"YTRACK_HOST=http://ytrack.invalid", token},
			"a silent host":     {"YTRACK_HOST=http://" + silent.Addr().String(), token},
			"a silent TLS host": {"YTRACK_HOST=https://" + silent.Addr().String(), token},
		} {
			for _, words := range [][]string{{"__complete", "issue", "view", ""}, {"__complete", "issue", "list", "--project", ""}} {
				t.Run(name+"/"+what+"/"+words[2], func(t *testing.T) {
					t.Parallel()
					want, _ := complete(t, goBin, env, words)
					got, took := complete(t, bin, env, words)
					compare(t, got, want)
					if took > 2500*time.Millisecond {
						t.Errorf("answered after %v, want 2s at most", took)
					}
				})
			}
		}
		t.Run(name+"/environment", func(t *testing.T) {
			for _, env := range []string{
				"YTRACK_COMPLETION_DESCRIPTIONS=0", "YTRACK_COMPLETION_DESCRIPTIONS=x", "COBRA_COMPLETION_DESCRIPTIONS=false", "BASH_COMP_DEBUG_FILE=log",
			} {
				for _, words := range [][]string{{"__complete", "is"}, {"__completeNoDesc", "is"}, {"__complete", "issue", "--bogus", ""}} {
					want, _ := complete(t, goBin, []string{env}, words)
					got, _ := complete(t, bin, []string{env}, words)
					compare(t, got, want)
				}
			}
		})
	}
}

// shellLines are what someone types before pressing Tab.
var shellLines = []string{
	"ytrack ", "ytrack iss", "ytrack issue l", "ytrack issue list --", "ytrack issue list --li", "ytrack issue list --json ", "ytrack issue list --json id,s",
	"ytrack issue list --json=s", "ytrack issue view ", "ytrack issue view NSR-", "ytrack issue view nsr", "ytrack issue list --project ", "ytrack issue list --project N",
	"ytrack issue activities --category ", "ytrack skill ", "ytrack completion ", "ytrack nope ", "ytrack issue attach NSR-1 ",
}

const bashDriver = `
source /usr/share/bash-completion/bash_completion
source "$1"
while IFS= read -r line; do
  read -ra COMP_WORDS <<<"$line"
  [[ $line == *' ' ]] && COMP_WORDS+=("")
  # Readline also breaks words at "=".
  last=${COMP_WORDS[-1]}
  if [[ $last == *=* ]]; then
    unset 'COMP_WORDS[-1]'; COMP_WORDS+=("${last%%=*}" = "${last#*=}")
  fi
  COMP_CWORD=$((${#COMP_WORDS[@]} - 1)) COMP_LINE=$line COMP_POINT=${#line} COMP_TYPE=63 COMP_KEY=9
  COMPREPLY=()
  __start_ytrack
  printf '# %s\n' "$line"
  printf '%s\n' "${COMPREPLY[@]}"
done
`

// zshDriver presses Tab in an interactive zsh and prints what its completion
// system was given to offer.
const zshDriver = `
zmodload zsh/zpty
while IFS= read -r line; do
  print -r -- "# $line"
  zpty z zsh -f -i
  zpty -w z "PROMPT=; source $1"
  zpty -r z out '*READY*'
  zpty -w -n z "$line"$'\t'
  zpty -r z out '*BEGIN*END*'
  zpty -d z
  out=${out##*BEGIN}
  print -r -- "${${out%END*}//$'\r'/}"
done
`

const zshSetup = `
unsetopt beep; stty -echo
fpath=(%[1]s $fpath)
autoload -Uz compinit; compinit -u -d %[1]s/dump
bindkey '^I' complete-word
compadd() {
  if [[ ${@[1,(i)(-|--)]} == *-(O|A|D)\ * ]]; then
    builtin compadd "$@"; return
  fi
  typeset -a hits texts
  (( $@[(I)-d] )) && texts=("${(@P)${@[$((${@[(i)-d]} + 1))]}}")
  builtin compadd -A hits -D texts "$@"
  integer i
  for (( i = 1; i <= $#hits; i++ )); do print -r -- "$hits[i] | $texts[i]"; done
}
begin() { print BEGIN }
finish() { print END; exit }
compprefuncs=(begin) comppostfuncs=(finish)
print READY
`

const fishDriver = `
source $argv[1]
while read -l line
  echo "# $line"
  complete -C "$line"
end
`

// TestCompletionInShells loads the Go build's script in each shell installed
// here, as an installed completion, and compares what Tab offers with each
// binary called ytrack on PATH.
func TestCompletionInShells(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	yt := cmdtest.NewFakeYouTrack(t, "")
	yt.SeedSampleIssues()
	yt.SeedSampleProjects()
	for shell, driver := range map[string]string{"bash": bashDriver, "zsh": zshDriver, "fish": fishDriver} {
		t.Run(shell, func(t *testing.T) {
			path, err := exec.LookPath(shell)
			if err != nil {
				t.Skip(shell + " is not installed")
			}
			script, err := exec.CommandContext(t.Context(), goBin, "completion", shell).Output()
			if err != nil {
				t.Fatal(err)
			}
			offered := func(bin string) string {
				home := newHome(t)
				put(t, filepath.Join(home, "_ytrack"), string(script))
				put(t, filepath.Join(home, "driver"), driver)
				loaded := filepath.Join(home, "_ytrack")
				if shell == "zsh" {
					loaded = filepath.Join(home, "setup")
					put(t, loaded, fmt.Sprintf(zshSetup, home))
				}
				if err := os.Symlink(bin, filepath.Join(home, "ytrack")); err != nil {
					t.Fatal(err)
				}
				ctx, cancel := context.WithTimeout(t.Context(), time.Minute)
				defer cancel()
				cmd := exec.CommandContext(ctx, path, filepath.Join(home, "driver"), loaded)
				cmd.Dir = home
				cmd.Env = []string{
					"HOME=" + home, "PATH=" + home + ":/usr/bin:/bin", "TERM=xterm", "LANG=C.UTF-8", "COLUMNS=200",
					"YTRACK_HOST=" + yt.URL(), "YTRACK_TOKEN=" + yt.Token, "YTRACK_NO_UPDATE_NOTIFIER=1",
				}
				cmd.Stdin = strings.NewReader(strings.Join(shellLines, "\n") + "\n")
				var stderr bytes.Buffer
				cmd.Stderr = &stderr
				out, err := cmd.Output()
				if err != nil {
					t.Fatalf("%v\n%s%s", err, out, stderr.String())
				}
				return string(out)
			}
			want := offered(goBin)
			if shell == "bash" && runtime.GOOS != "linux" && idle(want) {
				version, _ := exec.CommandContext(t.Context(), path, "-c", "echo $BASH_VERSION; ls /usr/share/bash-completion/bash_completion").CombinedOutput()
				t.Skipf("the Go build completes nothing in this bash either: its script needs bash 4 and the bash-completion package, and here is\n%s", version)
			}
			// The lines that must offer something, so an idle driver fails.
			for _, sign := range []string{"issue", "list", "--limit", "id,summary", "NSR-1", "NSR", "fields"} {
				if !strings.Contains(want, sign) {
					t.Fatalf("the Go build does not offer %q:\n%s", sign, want)
				}
			}
			for name, bin := range ports {
				t.Run(name, func(t *testing.T) {
					got, wanted := byLine(offered(bin)), byLine(want)
					for _, l := range shellLines {
						if got[l] != wanted[l] {
							t.Errorf("%q offers:\n%s\nwant:\n%s", l, got[l], wanted[l])
						}
					}
				})
			}
		})
	}
}

// idle reports whether a driver's output offers nothing for any line.
func idle(out string) bool {
	for _, offers := range byLine(out) {
		if strings.TrimSpace(offers) != "" {
			return false
		}
	}
	return true
}

// byLine splits a driver's output by the line each part answers.
func byLine(out string) map[string]string {
	parts, line := map[string]string{}, ""
	for s := bufio.NewScanner(strings.NewReader(out)); s.Scan(); {
		if l, ok := strings.CutPrefix(s.Text(), "# "); ok {
			line = l
			continue
		}
		parts[line] += s.Text() + "\n"
	}
	return parts
}
