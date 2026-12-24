package parity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"
)

// skillCases are the parity cases of `ytrack skill` that name no version:
// the builds of TestParity may differ in it. The rest are in skillFlows.
var skillCases = [][]string{
	{"skill", "--help"},
	{"skill"},
	{"skill", "nope"},
	{"skill", "print", "--help"},
	{"skill", "print", "extra"},
	{"skill", "install", "--help"},
	{"skill", "install", "extra"},
	{"skill", "install", "--dir"},
	{"skill", "install", "--dir", ""},
	{"skill", "install", "--json=x"},
	{"skill", "list", "--help"},
	{"skill", "list"},
	{"skill", "list", "--json"},
	{"skill", "list", "extra"},
	{"skill", "sync", "--help"},
	{"skill", "sync"},
	{"skill", "sync", "--force"},
	{"skill", "sync", "extra"},
	{"skill", "uninstall", "--help"},
	{"skill", "uninstall"},
	{"skill", "uninstall", "--dir", ""},
	{"skill", "uninstall", "extra"},
}

// skillStep is one step of a flow: a command of the build under test, a
// command of the Go build (seed), or a change to the files (do).
type skillStep struct {
	args []string
	seed bool
	do   func(t *testing.T, home string)
	env  []string
	dir  string
}

func skill(words ...string) skillStep { return skillStep{args: append([]string{"skill"}, words...)} }

func seeded(words ...string) skillStep {
	s := skill(words...)
	s.seed = true
	return s
}

func change(do func(t *testing.T, home string)) skillStep { return skillStep{do: do} }

func (s skillStep) in(dir string) skillStep { s.dir = dir; return s }

func (s skillStep) with(env ...string) skillStep { s.env = env; return s }

const registryFile = ".local/state/ytrack/skills.yml"

// restamp gives the copy in dir another version, as another release wrote it.
func restamp(version string, dirs ...string) skillStep {
	return change(func(t *testing.T, home string) {
		t.Helper()
		for _, d := range dirs {
			edit(t, filepath.Join(home, d, "ytrack", "SKILL.md"), regexp.MustCompile(`(?m)^  version:.*`), `  version: "`+version+`"`)
		}
	})
}

// synced gives the registry another version.
func synced(version string) skillStep {
	return change(func(t *testing.T, home string) {
		t.Helper()
		edit(t, filepath.Join(home, registryFile), regexp.MustCompile(`(?m)^synced:.*`), "synced: "+version)
	})
}

func edit(t *testing.T, path string, old *regexp.Regexp, text string) {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if !old.Match(b) {
		t.Fatalf("%s does not match %s", path, old)
	}
	put(t, path, string(old.ReplaceAllLiteral(b, []byte(text))))
}

func put(t *testing.T, path, text string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
}

// homePath is a path below the home directory in the text of a file.
var homePath = regexp.MustCompile(`"?\{HOME\}[^"\n]*`)

// file writes a file; {HOME} in text stands for the home directory.
func file(path, text string) skillStep {
	return change(func(t *testing.T, home string) {
		t.Helper()
		put(t, filepath.Join(home, path), homePath.ReplaceAllStringFunc(text, func(p string) string {
			quote, rest, _ := strings.Cut(p, "{HOME}")
			p = filepath.FromSlash(home + rest)
			if quote != "" { // where YAML reads a backslash as an escape
				p = strings.ReplaceAll(p, `\`, `\\`)
			}
			return quote + p
		}))
	})
}

func remove(path string) skillStep {
	return change(func(t *testing.T, home string) {
		t.Helper()
		if err := os.RemoveAll(filepath.Join(home, path)); err != nil {
			t.Fatal(err)
		}
	})
}

func symlink(target, path string) skillStep {
	return change(func(t *testing.T, home string) {
		t.Helper()
		path := filepath.Join(home, path)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(target, path); err != nil {
			t.Fatal(err)
		}
	})
}

func chmod(path string, mode os.FileMode) skillStep {
	return change(func(t *testing.T, home string) {
		t.Helper()
		if err := os.Chmod(filepath.Join(home, path), mode); err != nil {
			t.Fatal(err)
		}
	})
}

const (
	agents = ".agents/skills"
	claude = ".claude/skills"
)

// skillFlows are sequences over one home directory. Both builds start from
// the same files and must print and leave the same.
var skillFlows = []struct {
	name  string
	steps []skillStep
}{
	{"copies an older Go build installed", []skillStep{
		seeded("install"),
		seeded("install", "--dir", "~/.cursor/skills"),
		restamp("0.1.0", agents, claude, ".cursor/skills"),
		synced("0.1.0"),
		skill("list"),
		skill("list", "--json"),
		skill("sync"),
		skill("sync"),
		skill("list"),
	}},
	{"a new install", []skillStep{
		skill("print"),
		skill("install"),
		skill("install", "--json"),
		skill("install", "--dir", "~/.grok/skills/", "--json"),
		skill("install", "--dir=~"),
		skill("list"),
		skill("uninstall", "--dir", "~/.grok/skills"),
		skill("uninstall", "--dir", "~/.grok/skills"),
		skill("uninstall", "--dir", claude),
		skill("list", "--json"),
	}},
	{"deleted, edited and replaced copies", []skillStep{
		seeded("install"),
		seeded("install", "--dir", ".codex/skills"),
		seeded("install", "--dir", ".grok/skills"),
		remove(agents + "/ytrack"),
		file(claude+"/ytrack/SKILL.md", "---\nname: ytrack\nmetadata:\n  version: 0.10\n---\nmine\n"),
		file(claude+"/ytrack/notes.md", "mine\n"),
		file(".codex/skills/ytrack/SKILL.md", "---\nname: another\n---\n"),
		file(".grok/skills/ytrack/SKILL.md", "no frontmatter\n"),
		skill("list"),
		skill("sync"),
		skill("install", "--dir", ".codex/skills"),
		skill("install", "--dir", ".codex/skills", "--json"),
		skill("uninstall", "--dir", ".codex/skills"),
		skill("list"),
	}},
	{"every copy deleted", []skillStep{
		seeded("install"),
		remove(".agents"),
		remove(".claude"),
		skill("sync"),
		skill("sync"),
	}},
	{"a copy in a repository", []skillStep{
		file("repo/.git/HEAD", ""),
		file("plain/x", ""),
		seeded("install", "--dir", ".claude/skills").in("repo"),
		seeded("install", "--dir", "skills").in("plain"),
		restamp("0.1.0", "repo/.claude/skills", "plain/skills"),
		skill("list"),
		skill("list", "--json"),
		skill("sync"),
		skill("sync", "--force"),
		skill("install", "--dir", "../repo/./.claude/skills").in("plain"),
		skill("list"),
	}},
	{"a copy from a newer ytrack", []skillStep{
		seeded("install"),
		restamp("99.0.0", claude),
		synced("99.0.0"),
		skill("list"),
		skill("sync"),
		skill("sync", "--force"),
		skill("list"),
	}},
	{"copies ytrack never recorded", []skillStep{
		seeded("install"),
		remove(".local"),
		restamp("0.2.0", agents),
		restamp("0.10.0-rc.1", claude),
		file(".pi/agent/skills/ytrack/SKILL.md", "---\nname: 'ytrack'\n---\n"),
		file(".copilot/skills/ytrack/SKILL.md", "---\nname: other\n---\n"),
		skill("list"),
		skill("sync"),
	}},
	{"one copy linked into other directories", []skillStep{
		seeded("install", "--dir", agents),
		symlink("../../.agents/skills/ytrack", claude+"/ytrack"),
		symlink("{none}", ".codex/skills/ytrack"),
		restamp("0.1.0", agents),
		skill("list"),
		skill("sync"),
		skill("install", "--dir", claude),
		skill("install", "--dir", ".codex/skills"),
		skill("uninstall", "--dir", claude),
		skill("uninstall", "--dir", ".codex/skills"),
		skill("list"),
	}},
	{"a link recorded before the copy it leads to", []skillStep{
		seeded("install", "--dir", "real"),
		symlink("../../real/ytrack", claude+"/ytrack"),
		file(registryFile, "dirs: ['{HOME}/.claude/skills']\n"),
		skill("install", "--dir", "real"),
		skill("list"),
	}},
	{"a registry with odd contents", []skillStep{
		seeded("install", "--dir", "a: b #c"),
		seeded("install", "--dir", "it's"),
		seeded("install", "--dir", "ñ 😀"),
		seeded("install", "--dir", "<&>"),
		skill("install", "--dir", "end:"),
		skill("list", "--json"),
		skill("sync"),
		file(registryFile, "synced: 1.50\nother: {a: 1}\ndirs:\n  - \"{HOME}/it's\"\n  - ~\n  - {HOME}/gone\n"),
		skill("list"),
		skill("uninstall", "--dir", "it's"),
	}},
	{"directories that cannot be written", []skillStep{
		seeded("install"),
		restamp("0.1.0", agents, claude),
		synced("0.1.0"),
		file("file", ""),
		file("locked/x", ""),
		chmod(claude, 0o500),
		chmod("locked", 0o500),
		skill("sync"),
		skill("install", "--dir", "file"),
		skill("install", "--dir", "file/skills"),
		skill("install", "--dir", "locked/a/b"),
		skill("install"),
		chmod(claude, 0o700),
		chmod("locked", 0o700),
		skill("sync"),
	}},
	{"a registry that cannot be written", []skillStep{
		seeded("install"),
		restamp("0.1.0", agents, claude),
		chmod(".local/state/ytrack", 0o500),
		skill("list"),
		skill("install"),
		chmod(".local/state/ytrack", 0o700),
		skill("list"),
	}},
	{"no home directory", []skillStep{
		skill("install").with("HOME=", "USERPROFILE="),
		skill("list").with("HOME=", "USERPROFILE="),
		skill("list").with("HOME=", "USERPROFILE=", "XDG_STATE_HOME=/nonexistent"),
		skill("install", "--dir", "here").with("HOME=", "USERPROFILE="),
	}},
	{"a state directory of its own", []skillStep{
		change(func(t *testing.T, home string) {
			t.Helper()
			put(t, filepath.Join(home, "own", "x"), "")
		}),
		skill("install").with("XDG_STATE_HOME={HOME}/own"),
		skill("list").with("XDG_STATE_HOME={HOME}/own"),
	}},
}

// tempName is the part of a temporary file's name that differs by run.
var tempName = regexp.MustCompile(`(\.ytrack-skill-(?:new|old)-|\.skills-?\.?)[0-9]+`)

func runSkill(t *testing.T, bin, home string, s skillStep) outcome {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, s.args...)
	cmd.Dir = filepath.Join(home, s.dir)
	cmd.Env = []string{
		"HOME=" + home, "USERPROFILE=" + home, "PWD=" + cmd.Dir, "PATH=" + os.Getenv("PATH"), "TZ=UTC",
		"YTRACK_HOST=http://127.0.0.1:1", "YTRACK_TOKEN=perm-x", "YTRACK_NO_UPDATE_NOTIFIER=1",
	}
	for _, v := range s.env {
		cmd.Env = append(cmd.Env, strings.ReplaceAll(v, "{HOME}", home))
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	clean := func(s string) string {
		return tempName.ReplaceAllString(hideHome(s, home), "${1}N")
	}
	return outcome{stdout: clean(stdout.String()), stderr: clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
}

// hideHome replaces the home directory however it is written: on Windows also
// with slashes, and with the backslashes escaped in JSON and YAML.
func hideHome(s, home string) string {
	escaped := strings.ReplaceAll(home, `\`, `\\`)
	return strings.NewReplacer(escaped, "HOME", home, "HOME", filepath.ToSlash(home), "HOME").Replace(s)
}

// tree is every file below home with its mode and content or link target.
func tree(t *testing.T, home string) string {
	t.Helper()
	var b strings.Builder
	err := filepath.WalkDir(home, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		fi, err := d.Info()
		if err != nil {
			return err
		}
		fmt.Fprintf(&b, "== %s %s\n", strings.TrimPrefix(p, home), fi.Mode())
		switch {
		case d.IsDir():
		case fi.Mode()&fs.ModeSymlink != 0:
			target, err := os.Readlink(p)
			b.WriteString(target + "\n")
			return err
		default:
			text, err := os.ReadFile(p)
			b.WriteString(hideHome(string(text), home))
			return err
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return b.String()
}

func newHome(t *testing.T) string {
	t.Helper()
	home, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	// A failed step may leave a directory that TempDir cannot remove.
	t.Cleanup(func() {
		_ = filepath.WalkDir(home, func(p string, d fs.DirEntry, _ error) error {
			if d != nil && d.IsDir() {
				_ = os.Chmod(p, 0o700)
			}
			return nil
		})
	})
	return home
}

// firstDiff is the first line where got and want differ, with its file.
func firstDiff(got, want string) string {
	g, w := strings.Split(got, "\n"), strings.Split(want, "\n")
	at := ""
	for i := range max(len(g), len(w)) {
		var a, b string
		if i < len(g) {
			a = g[i]
		}
		if i < len(w) {
			b = w[i]
		}
		if a != b {
			return fmt.Sprintf("after %s:\n%s\nwant:\n%s", at, a, b)
		}
		if strings.HasPrefix(a, "== ") {
			at = a
		}
	}
	return ""
}

// sameVersion skips the test unless both builds call themselves the same:
// copies, the registry and most messages carry the version.
func sameVersion(t *testing.T, goBin, bin string) {
	t.Helper()
	version := func(bin string) string {
		out, err := exec.CommandContext(t.Context(), bin, "version").Output()
		if err != nil {
			t.Fatal(err)
		}
		return strings.Fields(string(out))[2]
	}
	if g, r := version(goBin), version(bin); g != r {
		t.Skipf("the builds are versions %s and %s: build Rust with YTRACK_VERSION=%s", g, r, g)
	}
}

// TestSkillParity runs skillFlows with both builds. After each flow the Go
// build reads what the port left, as after a downgrade.
func TestSkillParity(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	for name, bin := range ports {
		for _, f := range skillFlows {
			t.Run(name+"/"+f.name, func(t *testing.T) {
				t.Parallel()
				sameVersion(t, goBin, bin)
				ours, theirs := newHome(t), newHome(t)
				for i, s := range slices.Concat(f.steps, []skillStep{seeded("list", "--json"), seeded("sync")}) {
					if s.do != nil {
						s.do(t, ours)
						s.do(t, theirs)
						continue
					}
					tested := bin
					if s.seed {
						tested = goBin
					}
					t.Run(fmt.Sprintf("%d %s", i+1, strings.Join(s.args, " ")), func(t *testing.T) {
						compare(t, runSkill(t, tested, ours, s), runSkill(t, goBin, theirs, s))
						if d := firstDiff(tree(t, ours), tree(t, theirs)); d != "" {
							t.Errorf("files differ %s", d)
						}
					})
				}
			})
		}
	}
}

// TestSkillStateNotUTF8 keeps the registry in a folder whose name is not UTF-8.
func TestSkillStateNotUTF8(t *testing.T) {
	t.Parallel()
	if runtime.GOOS != "linux" {
		t.Skip("other systems have no such names")
	}
	goBin, ports := binaries(t)
	for name, bin := range ports {
		t.Run(name, func(t *testing.T) {
			sameVersion(t, goBin, bin)
			ours, theirs := newHome(t), newHome(t)
			for _, s := range []skillStep{skill("install"), skill("list", "--json", "path,status"), skill("sync")} {
				s = s.with("XDG_STATE_HOME={HOME}/caf\xe9")
				compare(t, runSkill(t, bin, ours, s), runSkill(t, goBin, theirs, s))
			}
			if d := firstDiff(tree(t, ours), tree(t, theirs)); d != "" {
				t.Errorf("files differ %s", d)
			}
			if _, err := os.Stat(filepath.Join(ours, "caf\xe9", "ytrack")); err != nil {
				t.Error(err)
			}
		})
	}
}

// TestSkillRace installs one copy with both builds at once: every install
// succeeds and leaves one whole copy and nothing temporary.
func TestSkillRace(t *testing.T) {
	goBin, ports := binaries(t)
	for name, bin := range ports {
		t.Run(name, func(t *testing.T) {
			sameVersion(t, goBin, bin)
			home := newHome(t)
			done := make(chan outcome)
			for i := range 16 {
				go func() { done <- runSkill(t, []string{goBin, bin}[i%2], home, skill("install")) }()
			}
			for range 16 {
				if o := <-done; o.code != 0 {
					t.Errorf("exit %d: %s", o.code, o.stderr)
				}
			}
			want := newHome(t)
			runSkill(t, goBin, want, skill("install"))
			// The folders are listed in the order they were recorded in.
			sorted := func(tree string) string {
				lines := strings.Split(tree, "\n")
				slices.Sort(lines)
				return strings.Join(lines, "\n")
			}
			if d := firstDiff(sorted(tree(t, home)), sorted(tree(t, want))); d != "" {
				t.Errorf("files differ %s", d)
			}
		})
	}
}

// TestSkillRefresh runs an ordinary command over copies of an older release
// with both builds.
func TestSkillRefresh(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	for name, bin := range ports {
		for _, words := range []string{"version", "auth", "auth paths", "help", "completion bash", "doctor", "skill print", "__complete issue l", "issue list --help"} {
			t.Run(name+"/"+words, func(t *testing.T) {
				sameVersion(t, goBin, bin)
				ours, theirs := newHome(t), newHome(t)
				for _, home := range []string{ours, theirs} {
					runSkill(t, goBin, home, skill("install"))
					restamp("0.1.0", agents, claude).do(t, home)
					synced("0.1.0").do(t, home)
				}
				// doctor asks the keyring, which must not be the user's own.
				s := skillStep{args: strings.Fields(words)}.with("DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus", "XDG_RUNTIME_DIR={HOME}")
				runSkill(t, bin, ours, s)
				runSkill(t, goBin, theirs, s)
				if d := firstDiff(tree(t, ours), tree(t, theirs)); d != "" {
					t.Errorf("files differ %s", d)
				}
			})
		}
	}
}
