package parity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"mime"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// readFlow is one command with what surrounds it: a server's behaviour, files
// in the working directory, standard input and a terminal.
type readFlow struct {
	name  string
	args  []string
	setup func(yt *cmdtest.FakeYouTrack)
	files map[string]string
	stdin string
	env   []string
	// fd3 is what a pipe at /dev/fd/3 gives; fifo names a FIFO to make.
	fd3, fifo string
	// term runs the command on a color terminal of that many columns, and
	// types stdin there.
	term int
	// looseScreen skips the screen, whose echo of typed text can come early.
	looseScreen bool
	// want is a part of the output that both builds must have.
	want string
}

var (
	randomName = regexp.MustCompile(`ytrack-(comment-|download-)?[0-9]+`)
	bigText    = "<p>" + strings.Repeat("log line\n", 20_000) + "</p>"
)

// runFlow runs one build in a directory of its own and returns what it
// printed and left on disk.
func runFlow(t *testing.T, bin, url string, f readFlow) outcome {
	t.Helper()
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	work, tmp := filepath.Join(dir, "work"), filepath.Join(dir, "tmp")
	for _, d := range []string{work, tmp} {
		if err := os.MkdirAll(d, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	for name, text := range f.files {
		p := filepath.Join(work, name)
		if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	ctx, cancel := context.WithTimeout(t.Context(), 60*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, f.args...)
	if f.term > 0 {
		words := []string{shellWord(bin)}
		for _, a := range f.args {
			words = append(words, shellWord(a))
		}
		line := fmt.Sprintf("stty rows 40 cols %d; exec %s", f.term, strings.Join(words, " "))
		cmd = exec.CommandContext(ctx, "script", "-qec", line, os.DevNull)
	}
	cmd.Dir = work
	cmd.Env = append(osEnv(), []string{
		"HOME=" + dir, "PATH=" + os.Getenv("PATH"), "TZ=UTC", "TERM=xterm-256color", "SHELL=/bin/sh", "TMPDIR=" + tmp,
		"YTRACK_CONFIG_DIR=" + filepath.Join(dir, "config"), "YTRACK_CACHE_DIR=" + filepath.Join(dir, "cache"),
		"YTRACK_HOST=" + url, "YTRACK_TOKEN=" + fakeToken, "YTRACK_NO_UPDATE_NOTIFIER=1",
		"TEMP=" + tmp, "TMP=" + tmp,
	}...)
	cmd.Env = append(cmd.Env, f.env...)
	if f.fd3 != "" {
		r, w, err := os.Pipe()
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = r.Close() }()
		cmd.ExtraFiles = []*os.File{r}
		go func() {
			_, _ = io.WriteString(w, f.fd3)
			_ = w.Close()
		}()
	}
	if f.fifo != "" {
		path := filepath.Join(work, f.fifo)
		if out, err := exec.CommandContext(ctx, "mkfifo", path).CombinedOutput(); err != nil {
			t.Skipf("mkfifo: %v: %s", err, out)
		}
		go func() {
			if w, err := os.OpenFile(path, os.O_WRONLY, 0); err == nil {
				_, _ = io.WriteString(w, "line 1\nline 2\n")
				_ = w.Close()
			}
		}()
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = strings.NewReader(f.stdin), &stdout, &stderr
	err = cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	clean := func(s string) string {
		s = strings.NewReplacer(url, "http://fake", strings.TrimPrefix(url, "http://"), "fake", dir, "DIR").Replace(s)
		return randomName.ReplaceAllString(s, "ytrack-${1}N")
	}
	o := outcome{stdout: clean(stdout.String()), stderr: clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
	if !strings.Contains(o.stdout+o.stderr, f.want) {
		t.Errorf("%s: the output lacks %q:\n%s%s", filepath.Base(bin), f.want, o.stdout, o.stderr)
	}
	if strings.Contains(o.stdout+o.stderr, fakeToken) {
		t.Errorf("%s printed the token", filepath.Base(bin))
	}
	if f.looseScreen {
		o.stdout = ""
	}
	// The files left behind count as output.
	o.stderr += clean(filesLeft(t, work, f.fifo) + filesLeft(t, tmp, ""))
	return o
}

// posix reports whether a flow needs what Windows does not have.
func (f readFlow) posix() bool {
	odd := f.fd3 != "" || f.fifo != ""
	for _, v := range f.env {
		odd = odd || strings.HasPrefix(v, "YTRACK_EDITOR=") || strings.HasPrefix(v, "YTRACK_BROWSER=")
	}
	for name := range f.files {
		odd = odd || strings.ContainsAny(name, "\"\\\t*") || strings.HasSuffix(name, ".")
	}
	for _, a := range f.args {
		odd = odd || strings.HasPrefix(a, "/proc/")
	}
	return odd
}

func shellWord(s string) string { return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'" }

// filesLeft is every file below dir with its mode and content.
func filesLeft(t *testing.T, dir, skip string) string {
	t.Helper()
	var b strings.Builder
	err := filepath.WalkDir(dir, func(p string, d fs.DirEntry, err error) error {
		if err != nil || p == dir || (skip != "" && d.Name() == skip) {
			return err
		}
		fi, err := d.Info()
		if err != nil {
			return err
		}
		fmt.Fprintf(&b, "== %s %s\n", p, fi.Mode())
		if d.IsDir() {
			return nil
		}
		text, err := os.ReadFile(p)
		fmt.Fprintf(&b, "%q\n", text)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	return b.String()
}

// sent describes a request with what must match in both builds. The boundary
// of a multipart body is random.
func sent(r cmdtest.Request) string {
	body, kind := r.Body, r.Header.Get("Content-Type")
	if _, params, err := mime.ParseMediaType(kind); err == nil && params["boundary"] != "" {
		if len(params["boundary"]) != 60 {
			body += " (another boundary length)"
		}
		body = strings.ReplaceAll(body, params["boundary"], "BOUNDARY")
		kind = strings.ReplaceAll(kind, params["boundary"], "BOUNDARY")
	}
	h := r.Header
	return fmt.Sprintf("%s %s?%s %s|%s|%s|%s|%s\n%s", r.Method, r.Path, r.RawQuery, kind, h.Get("Content-Length"), h.Get("Accept"),
		h.Get("Accept-Encoding"), h.Get("Authorization"), body)
}

// compareFlows runs each flow with both builds, each against a server of its
// own.
func compareFlows(t *testing.T, flows []readFlow) {
	t.Helper()
	b := builds(t)
	for _, f := range flows {
		t.Run(f.name, func(t *testing.T) {
			t.Parallel()
			if runtime.GOOS == "windows" && f.posix() {
				t.Skip("needs a POSIX shell, pipes or file names")
			}
			if f.term > 0 {
				if _, err := exec.LookPath("script"); err != nil || runtime.GOOS != "linux" {
					t.Skip("needs util-linux's script")
				}
			}
			run := func(bin string) outcome {
				yt := cmdtest.NewFakeYouTrack(t, "")
				yt.Token = fakeToken
				yt.SeedSampleIssues()
				yt.SeedSampleProjects()
				yt.SeedSampleAttachments()
				yt.SeedSampleHistory()
				if f.setup != nil {
					f.setup(yt)
				}
				o := runFlow(t, bin, yt.URL(), f)
				for _, r := range yt.Requests() {
					o.requests = append(o.requests, sent(r))
				}
				return o
			}
			want := run(b.golang)
			compare(t, run(b.rust), want)
		})
	}
}

const pngHead = "\x89PNG\r\n\x1a\n"

func uploadsToIssue(yt *cmdtest.FakeYouTrack) { yt.CommentUploadsToIssue = true }
func rejected(yt *cmdtest.FakeYouTrack)       { yt.RejectCommentUploads = true }
func dropped(names ...string) func(*cmdtest.FakeYouTrack) {
	return func(yt *cmdtest.FakeYouTrack) { yt.DropUploads = names }
}

// attachFlow comments on NSR-40 with body and attaches files.
func attachFlow(name, body string, setup func(*cmdtest.FakeYouTrack), files map[string]string, more ...string) readFlow {
	args := []string{"issue", "comment", "NSR-40", "--body", body}
	return readFlow{name: name, args: append(args, more...), setup: setup, files: files}
}

// TestParityReadUploads attaches files to issues and comments.
func TestParityReadUploads(t *testing.T) {
	t.Parallel()
	two := map[string]string{"a.png": "a", "b.png": "b"}
	names := []string{
		"a.sql", "b.sh", "notes.html", "UPPER.HTML", "x.JSON", "Makefile", "empty", "a.md", "a.rs", "b.C", "a.c", "a.tar.gz", "a.unknownext", "dot.", ".hidden",
		"with space.txt", `quote".txt`, `back\slash.txt`, "año 😀.txt", "semi;colon=1.txt", "tab\tname.txt", "100%.txt", "star*'.txt", "(1).go", "shot", "page", "bin",
	}
	contents := map[string]string{"shot": pngHead + strings.Repeat("\x00", 600), "page": "\n <!DOCTYPE html>", "bin": "a\x00b", "empty": "", "Makefile": strings.Repeat("all:\n", 200)}
	files := map[string]string{}
	for _, n := range names {
		c, ok := contents[n]
		if !ok {
			c = "content of " + n
		}
		files[n] = c
	}
	compareFlows(t, []readFlow{
		{name: "every kind of name", args: append([]string{"issue", "attach", "NSR-40"}, names...), files: files},
		{name: "as JSON", args: []string{"issue", "attach", "NSR-40", "a.png", "b.png", "--json", "name,id,size,mimeType"}, files: two},
		{name: "in a folder", args: []string{"issue", "attach", "NSR-40", "d/../d//a.txt", "./b.txt"}, files: map[string]string{"d/a.txt": "1", "b.txt": "2"}},
		{name: "two files with one name", args: []string{"issue", "attach", "NSR-40", "d/a.txt", "e/a.txt"}, files: map[string]string{"d/a.txt": "1", "e/a.txt": "2"}},
		{name: "one of three missing", args: []string{"issue", "attach", "NSR-40", "a.png", "gone", "b.png"}, files: two},
		{name: "unreadable", args: []string{"issue", "attach", "NSR-40", "/proc/self/mem"}},
		{name: "unknown issue", args: []string{"issue", "attach", "NOPE-1", "a.png"}, files: two},
		{name: "wrong token", args: []string{"issue", "attach", "NSR-40", "a.png"}, files: two, env: []string{"YTRACK_TOKEN=wrong"}},
		{name: "resent after a redirect", args: []string{"issue", "attach", "NSR-40", "a.png", "b.png"}, files: two, setup: (*cmdtest.FakeYouTrack).RedirectUploads},
		{name: "a pipe", args: []string{"issue", "attach", "NSR-40", "/dev/fd/3"}, fd3: bigText},
		{name: "a pipe resent after a redirect", args: []string{"issue", "attach", "NSR-40", "/dev/fd/3"}, fd3: bigText, setup: (*cmdtest.FakeYouTrack).RedirectUploads},
		{name: "a FIFO", args: []string{"issue", "attach", "NSR-40", "trace.log"}, fifo: "trace.log"},
		{name: "a large file", args: []string{"issue", "attach", "NSR-40", "big.log"}, files: map[string]string{"big.log": strings.Repeat("0123456789abcdef", 200_000)}},

		attachFlow("comment with two files", "Before: ![](a.png)", nil, two, "--attach", "a.png", "--attach", "b.png"),
		attachFlow("comment as JSON", "![](a.png)", nil, two, "--attach", "a.png", "--attach", "b.png", "--json", "id,url,issue,attachments"),
		attachFlow("references by path", "See ![](d/a.png) and [it](d/a.png) not (d/a.png)", nil, map[string]string{"d/a.png": "x"}, "--attach", "d/a.png"),
		attachFlow("kept on the issue, shown", "![](a.png) and [b](b.png)", uploadsToIssue, two, "--attach", "a.png", "--attach", "b.png", "--json", "url,attachments"),
		attachFlow("kept on the issue, one shown", "![](a.png)", uploadsToIssue, two, "--attach", "a.png", "--attach", "b.png"),
		attachFlow("kept on the issue, not named", "see the log", uploadsToIssue, two, "--attach", "a.png"),
		attachFlow("kept on the issue, named but not shown", "![](my shot.png)", uploadsToIssue, map[string]string{"my shot.png": "a"}, "--attach", "my shot.png", "--json", "attachments"),
		attachFlow("no comment uploads", "![](a.png)", rejected, two, "--attach", "a.png"),
		attachFlow("one lost", "![](a.png) ![](b.png)", dropped("b.png"), two, "--attach", "a.png", "--attach", "b.png"),
		attachFlow("one lost, as JSON", "![](a.png) ![](b.png)", dropped("b.png"), two, "--attach", "a.png", "--attach", "b.png", "--json", "attachments"),
		attachFlow("all lost", "![](a.png)", func(yt *cmdtest.FakeYouTrack) { rejected(yt); dropped("a.png")(yt) }, two, "--attach", "a.png"),
		attachFlow("a missing file posts nothing", "x", nil, two, "--attach", "a.png", "--attach", "gone.png"),
	})
}

func forbid(yt *cmdtest.FakeYouTrack)      { yt.ForbidCommentDeletes = true }
func hideComment(yt *cmdtest.FakeYouTrack) { yt.Comments["NSR-40"][1]["deleted"] = true }

// hostile fills the issue with text that would change a terminal.
func hostile(yt *cmdtest.FakeYouTrack) {
	bad := "a\x1b[31mb\tc\r\nd\x07\u0085e <&>"
	is := yt.Issues[0]
	is["summary"], is["description"] = bad, " \n"+bad+"\n\n"+strings.Repeat("long ", 40)
	yt.Comments["NSR-40"][0]["text"] = "\n" + bad + "\n\nlast\n"
	yt.Comments["NSR-40"][1]["author"] = nil
	yt.Comments["NSR-40"][2]["author"] = map[string]any{"login": "bot", "fullName": "bot"}
	yt.Attachments["NSR-40"][0]["name"] = "x\x1b[2J\ty.txt"
}

// oddIssue has empty and odd attributes.
func oddIssue(yt *cmdtest.FakeYouTrack) {
	is := yt.Issues[0]
	is["project"] = map[string]any{"shortName": "NSR", "name": "NSR"}
	is["reporter"], is["created"], is["summary"] = nil, nil, nil
	is["customFields"] = []any{
		map[string]any{"$type": "MultiUserIssueCustomField", "name": "Assignee", "value": []any{map[string]any{"login": "x"}}},
		map[string]any{"$type": "StateIssueCustomField", "name": "State", "value": map[string]any{"name": "Fixed"}},
		map[string]any{"$type": "SingleEnumIssueCustomField", "name": "Priority", "value": map[string]any{"name": "Critical"}},
		map[string]any{"$type": "Odd", "name": "Odd one with a long name", "value": []any{1, "two", nil}},
		map[string]any{"$type": "SimpleIssueCustomField", "name": "Text", "value": "plain"},
		map[string]any{"$type": "MultiVersionIssueCustomField", "name": "None", "value": []any{}},
	}
	yt.Comments["NSR-40"] = yt.Comments["NSR-40"][:1]
}

func manyComments(yt *cmdtest.FakeYouTrack) {
	list := []map[string]any{}
	for i := range 250 {
		list = append(list, map[string]any{"id": fmt.Sprintf("4-%d", i), "text": fmt.Sprintf("comment %d", i), "created": 1791200000000 + i, "deleted": i%50 == 3})
	}
	yt.Comments["NSR-40"] = list
}

const sprint = "SprintCategory"

func oddHistory(yt *cmdtest.FakeYouTrack) {
	of := func(added, removed any) map[string]any {
		return map[string]any{"id": "a", "category": map[string]any{"id": sprint}, "added": added, "removed": removed}
	}
	yt.Activities["NSR-40"] = []map[string]any{
		of(true, 12.9), of([]any{nil, "x", []any{1e3, map[string]any{"name": "", "login": "l"}}}, map[string]any{"$type": "Thing"}),
		of(map[string]any{}, -5), of(map[string]any{"text": "a\nb", "presentation": "1h"}, nil),
	}
}

func knowsOnlyJroe(yt *cmdtest.FakeYouTrack) { yt.KnownUsers = []string{"jroe"} }

// stubEditor is an editor that writes text, with printf's escapes.
func stubEditor(text string) []string {
	return []string{"YTRACK_EDITOR=sh -c 'printf \"" + text + "\" > \"$0\"'"}
}

// onIssue is a flow of `ytrack issue`.
func onIssue(name string, setup func(*cmdtest.FakeYouTrack), args ...string) readFlow {
	return readFlow{name: name, setup: setup, args: append([]string{"issue"}, args...)}
}

// TestParityReadFlows covers what a plain run against the sample server does
// not: other server states, standard input, editors and browsers.
func TestParityReadFlows(t *testing.T) {
	t.Parallel()
	flows := []readFlow{}
	if runtime.GOOS != "windows" {
		for _, args := range posixCases {
			flows = append(flows, readFlow{name: strings.Join(args, " "), args: args})
		}
	}
	for _, args := range namedHostCases {
		flows = append(flows, readFlow{name: strings.Join(args, " "), args: args})
	}
	compareFlows(t, append(flows, []readFlow{
		onIssue("hostile text", hostile, "view", "NSR-40", "--comments"),
		onIssue("hostile text as JSON", hostile, "view", "NSR-40", "--json", "summary,description,comments"),
		onIssue("a line separator in JSON", func(yt *cmdtest.FakeYouTrack) { yt.Issues[0]["summary"] = "a\u2028b" }, "view", "NSR-40", "--json", "summary"),
		onIssue("hostile text in lists", hostile, "comment", "list", "NSR-40"),
		onIssue("hostile file names", hostile, "attachments", "NSR-40"),
		onIssue("odd fields", oddIssue, "view", "NSR-40"),
		onIssue("odd fields as JSON", oddIssue, "view", "NSR-40", "--json", "customFields,assignee,project,reporter,created"),
		onIssue("a deleted comment", hideComment, "view", "NSR-40", "--comments"),
		onIssue("a deleted comment as JSON", hideComment, "view", "NSR-40", "--json", "comments"),
		onIssue("a deleted comment in the list", hideComment, "comment", "list", "NSR-40"),
		onIssue("edit a deleted comment", hideComment, "comment", "edit", "NSR-40", "4-2", "-b", "x"),
		onIssue("restore a deleted comment", hideComment, "comment", "restore", "NSR-40", "4-2", "--json", "id,issue,deleted,permanent"),
		onIssue("many comments", manyComments, "comment", "list", "NSR-40", "-L", "0", "--json", "id"),
		onIssue("the latest of many comments", manyComments, "comment", "list", "NSR-40", "-L", "120", "--json", "id"),
		onIssue("many comments and a capped server", func(yt *cmdtest.FakeYouTrack) { manyComments(yt); yt.MaxTop = 30 }, "view", "NSR-40", "--json", "comments", "--jq", ".comments | length"),
		onIssue("odd history", oddHistory, "activities", "NSR-40", "-c", sprint, "--json", "id,timestamp,author,category,field,added,removed"),
		onIssue("odd history as a table", oddHistory, "activities", "NSR-40", "-c", sprint),
		onIssue("a count that takes a while", func(yt *cmdtest.FakeYouTrack) { yt.CountPending = 3 }, "count", "project: {NSR}"),
		onIssue("a query YouTrack refuses", knowsOnlyJroe, "list", "-q", "Assignee: nosuch", "--all"),
		onIssue("an unknown assignee", knowsOnlyJroe, "list", "-a", " nosuch "),
		onIssue("a list in pages", func(yt *cmdtest.FakeYouTrack) { yt.SeedIssues(250) }, "list", "-L", "0", "--json", "idReadable"),
		onIssue("a list from a capped server", func(yt *cmdtest.FakeYouTrack) { yt.SeedIssues(250); yt.MaxTop = 42 }, "list", "-L", "100", "--json", "idReadable"),
		onIssue("no issues", func(yt *cmdtest.FakeYouTrack) { yt.Issues = nil }, "list", "--json", "id"),
		onIssue("a refused delete", forbid, "comment", "delete", "NSR-40", "4-2", "--yes"),
		onIssue("a refused restore", forbid, "comment", "restore", "NSR-40", "4-2"),
		onIssue("a refused permanent delete", func(yt *cmdtest.FakeYouTrack) { yt.ForbidPermanentCommentDeletes = true }, "comment", "delete", "NSR-40", "4-2", "--permanent", "--yes"),

		{name: "a comment from standard input", args: []string{"issue", "comment", "NSR-40", "--body-file", "-"}, stdin: "from stdin\n\n"},
		{name: "a comment from a file", args: []string{"issue", "comment", "NSR-40", "-F", "n.md"}, files: map[string]string{"n.md": "bad \xff byte\n"}},
		{name: "an edit from standard input", args: []string{"issue", "comment", "edit", "2-4040", "4-1", "-F", "-", "--json", "id,text,updated,url"}, stdin: "from stdin"},
		{name: "a comment from the editor", args: []string{"issue", "comment", "NSR-40", "--editor", "--json", "id,url,issue"}, env: stubEditor(`Edited  \n\n`)},
		{name: "an editor that saves nothing", args: []string{"issue", "comment", "NSR-40", "--editor"}, env: stubEditor("")},
		{name: "an editor that fails", args: []string{"issue", "comment", "NSR-40", "--editor"}, env: []string{"YTRACK_EDITOR=sh -c 'exit 3'"}},
		{name: "a draft kept", args: []string{"issue", "comment", "NOPE-1", "--editor"}, env: stubEditor(`lost words\n`), want: "! the comment was not posted; your text is saved in "},
		{name: "a draft kept after a refusal", args: []string{"issue", "comment", "NSR-40", "--editor"}, env: append(stubEditor("lost words"), "YTRACK_TOKEN=wrong"), want: "your text is saved in "},
		{name: "no draft once posted", args: []string{"issue", "comment", "NSR-40", "--editor", "--attach", "a.png"}, files: map[string]string{"a.png": "a"}, env: stubEditor("![](a.png)"), setup: dropped("a.png")},
		onIssue("no draft of a text from a flag", nil, "comment", "NOPE-1", "--body", "x"),
		{name: "an edit in the editor", args: []string{"issue", "comment", "edit", "NSR-40", "4-1", "--editor"}, env: []string{"YTRACK_EDITOR=sh -c 'printf \" and prod\" >> \"$0\"'"}},
		{name: "an edit of a missing comment opens no editor", args: []string{"issue", "comment", "edit", "NSR-40", "4-99", "--editor"}, env: []string{"YTRACK_EDITOR=touch opened"}},
		{name: "a browser", args: []string{"issue", "view", "NSR-40", "--web"}, env: []string{"YTRACK_BROWSER=sh -c 'echo \"$0\" > opened'"}},
		{name: "a browser that fails", args: []string{"issue", "view", "NSR-40", "--web"}, env: []string{"YTRACK_BROWSER=sh -c 'exit 7'"}},
		{name: "a browser for another host", args: []string{"issue", "view", "x.example/issue/NSR-40", "--web"}, env: []string{"YTRACK_HOST=", "YTRACK_BROWSER=sh -c 'echo \"$0\" > opened'"}},
	}...))
}

// TestParityReadTerminal runs the commands on color terminals, wide and
// narrow, and answers their questions.
func TestParityReadTerminal(t *testing.T) {
	t.Parallel()
	flows := []readFlow{}
	for _, width := range []int{200, 50, 20} {
		on := func(name string, setup func(*cmdtest.FakeYouTrack), args ...string) {
			f := onIssue(fmt.Sprintf("%s at %d columns", name, width), setup, args...)
			f.term = width
			flows = append(flows, f)
		}
		on("view", nil, "view", "NSR-40", "--comments")
		on("a view of odd fields", oddIssue, "view", "NSR-40")
		on("a resolved issue", nil, "view", "NSR-41")
		on("hostile text", hostile, "view", "NSR-40", "--comments", "3")
		on("activities", nil, "activities", "NSR-40")
		on("watchers", nil, "watchers", "NSR-40")
		on("comments", hostile, "comment", "list", "NSR-40")
		on("attachments", hostile, "attachments", "NSR-40")
		on("completions", nil, "list", "--query-assist", "-q", "project: NSR #")
		on("no color", nil, "view", "NSR-40", "--no-color")
	}
	on := func(name, typed string, env []string, args ...string) {
		f := onIssue(name, nil, args...)
		f.term, f.stdin, f.env, f.looseScreen = 120, typed, env, typed != ""
		flows = append(flows, f)
	}
	on("JSON has no color", "", nil, "view", "NSR-40", "--json", "idReadable,summary")
	on("jq in color", "", nil, "view", "NSR-40", "--jq", ".project")
	on("a count", "", nil, "count")
	on("a comment", "", nil, "comment", "NSR-40", "-b", "x")
	on("a comment without a text flag", "", stubEditor("typed"), "comment", "NSR-40")
	on("an edit without a text flag", "", stubEditor("typed"), "comment", "edit", "NSR-40", "4-1")
	on("deleted", "", nil, "comment", "delete", "NSR-40", "4-2", "--yes")
	on("deleted for good", "", nil, "comment", "delete", "NSR-40", "4-2", "--yes", "--permanent")
	on("restored", "", nil, "comment", "restore", "2-4040", "4-2")
	on("a browser", "", []string{"YTRACK_BROWSER=true"}, "view", "NSR-40", "--web")
	on("an error", "", nil, "view", "NOPE-1")
	on("delete, yes", "maybe\nY\n", nil, "comment", "delete", "NSR-40", "4-2")
	on("delete, no", "n\n", nil, "comment", "delete", "NSR-40", "4-2")
	on("delete, no answer", "\x04", nil, "comment", "delete", "NSR-40", "4-2")
	on("delete for good, yes", "y\n", nil, "comment", "delete", "NSR-40", "4-2", "--permanent")
	on("delete a missing comment", "", nil, "comment", "delete", "NSR-40", "4-99")
	question := func(name, want string, setup func(*cmdtest.FakeYouTrack), more ...string) {
		f := onIssue(name, setup, append([]string{"comment", "delete", "NSR-40", "4-1"}, more...)...)
		f.term, f.stdin, f.looseScreen, f.want = 300, "n\n", true, want
		flows = append(flows, f)
	}
	question("the question", "Delete comment 4-1 on NSR-40 by jroe, \"Reproduced on staging.\"? It can be restored. (y/N)", nil)
	question("the question about a long comment", strings.TrimSpace(strings.Repeat("ñandú ", 10))+"…\", with its files? This cannot be undone. (y/N)", func(yt *cmdtest.FakeYouTrack) {
		yt.Comments["NSR-40"][0]["text"] = strings.Repeat("ñandú\n", 20)
	}, "--permanent")
	compareFlows(t, flows)
}

// TestParityReadAnswers gives every command answers that are errors, not JSON
// or empty.
func TestParityReadAnswers(t *testing.T) {
	t.Parallel()
	b := builds(t)
	const fail = `{"error":"Oops","error_description":"It <failed>"}`
	const any, object, list = 0, 1, 2
	type command struct {
		args []string
		// wants is the kind of JSON its first request must get. Go words
		// another kind with the names of its own types.
		wants int
	}
	commands := []command{
		{[]string{"view", "APP-1"}, object},
		{[]string{"view", "APP-1", "--json", "summary,comments"}, object},
		{[]string{"list"}, list},
		{[]string{"list", "--json", "summary"}, list},
		{[]string{"list", "-q", "x", "--query-assist"}, object},
		{[]string{"count", "x"}, object},
		{[]string{"activities", "APP-1"}, list},
		{[]string{"watchers", "APP-1"}, object},
		{[]string{"attachments", "APP-1"}, list},
		{[]string{"download", "APP-1"}, list},
		{[]string{"attach", "APP-1", "f.txt"}, list},
		{[]string{"comment", "APP-1", "-b", "x"}, object},
		{[]string{"comment", "APP-1", "-b", "x", "--attach", "f.txt"}, object},
		{[]string{"comment", "list", "APP-1"}, object},
		{[]string{"comment", "edit", "APP-1", "4-1", "-b", "x"}, object},
		{[]string{"comment", "delete", "APP-1", "4-1", "--yes"}, object},
		{[]string{"comment", "delete", "APP-1", "4-1", "--yes", "--permanent"}, any},
		{[]string{"comment", "restore", "APP-1", "4-1"}, object},
	}
	// These read a list after the object, which an object cannot answer too.
	lists := []string{"view APP-1 --json summary,comments", "comment APP-1 -b x --attach f.txt", "comment list APP-1"}
	for _, a := range []struct {
		name string
		code int
		body string
		is   int
	}{
		{"401", 401, fail, any},
		{"403", 403, fail, any},
		{"404", 404, fail, any},
		{"500", 500, fail, any},
		{"400", 400, `{"error":"invalid_query"}`, any},
		{"500 in HTML", 500, "<html>", any},
		{"404 without a body", 404, "", any},
		{"HTML", 200, "<html>", any},
		{"nothing", 200, "", any},
		{"blanks", 200, " \n", any},
		{"half", 200, `[{"id":"1"`, any},
		{"half an object", 200, `{"id":"1`, any},
		{"a bad escape", 200, `"a\x"`, any},
		{"null", 200, "null", any},
		{"an empty list", 200, "[]", list},
		{"more after a list", 200, "[] x", list},
		{"an empty object", 200, "{}", object},
		{"more after an object", 200, "{} x", object},
		{"half a character", 200, `{"summary":"a\ud83d","text":"\ud83d"}`, object},
	} {
		for _, c := range commands {
			line := strings.Join(c.args, " ")
			if a.is != any && c.wants != any && (a.is != c.wants || slices.Contains(lists, line)) {
				continue
			}
			t.Run(a.name+"/"+line, func(t *testing.T) {
				t.Parallel()
				rec := &recorder{}
				srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					_, _ = io.Copy(io.Discard, r.Body)
					rec.add(r.Method + " " + r.RequestURI)
					w.WriteHeader(a.code)
					_, _ = io.WriteString(w, a.body)
				}))
				defer srv.Close()
				run := func(bin string) outcome {
					rec.take()
					o := runFlow(t, bin, srv.URL, readFlow{args: append([]string{"issue"}, c.args...), files: map[string]string{"f.txt": "x"}})
					o.requests = rec.take()
					return o
				}
				want := run(b.golang)
				compare(t, run(b.rust), want)
			})
		}
	}
}
