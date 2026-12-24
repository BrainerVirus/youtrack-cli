//go:build linux

package parity

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

// editorRun is what a command that opened an editor did after a signal.
type editorRun struct {
	screen, code string
	posts        []string
	left         []string // the files in $TMPDIR with their text
}

var (
	draftName = regexp.MustCompile(`(ytrack-[a-z-]*)[0-9]+`)
	// The shell's own word for a program that a signal ended.
	shellNote = regexp.MustCompile(`(?m)^(.*: )?(line )?[0-9: ]*(Terminated|Hangup|Interrupt)\b.*\n`)
)

// editorCase is a command that opens an editor and what happens to it.
type editorCase struct {
	command, typed string
	editor         string // a script, where WAIT waits for the signal
	sig            syscall.Signal
	twice          bool // the signal is repeated until the command ends
	inRequest      bool // the signal comes when the text is being sent
	status         int  // the answer to the text, instead of a signal; -1 is none
}

// settled waits until a process has taken its signals and does nothing more,
// or has ended.
func settled(t *testing.T, pid int) {
	t.Helper()
	quiet := 0
	waitFor(t, "a quiet process", func() bool {
		tasks, _ := filepath.Glob(fmt.Sprintf("/proc/%d/task/*/status", pid))
		quiet++
		for _, task := range tasks {
			b, _ := os.ReadFile(task)
			if len(b) > 0 && !waitingState.Match(b) {
				quiet = 0
			}
		}
		return len(tasks) == 0 || quiet == 6
	})
}

var waitingState = regexp.MustCompile(`(?s)\nState:\t[SZ].*\nSigPnd:\t0+\nShdPnd:\t0+\n`)

// run runs the command on a pseudo-terminal and tells what is left.
func (c editorCase) run(t *testing.T, bin string) editorRun {
	t.Helper()
	command, typed, editor, sig, twice := c.command, c.typed, c.editor, c.sig, c.twice
	var mu sync.Mutex
	var r editorRun
	waiting := make(chan struct{}, 9)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, q *http.Request) {
		body, _ := io.ReadAll(q.Body)
		if q.Method != http.MethodGet {
			mu.Lock()
			r.posts = append(r.posts, q.Method+" "+q.URL.Path+" "+string(body))
			mu.Unlock()
			switch {
			case c.inRequest:
				waiting <- struct{}{}
				<-q.Context().Done()
				return
			case c.status < 0:
				panic(http.ErrAbortHandler)
			case c.status > 200:
				w.WriteHeader(c.status)
				_, _ = io.WriteString(w, `{"error":"Refused","error_description":"It is refused"}`)
				return
			}
		}
		if strings.HasSuffix(q.URL.Path, "/admin/projects") {
			text := `[{"id":"0-1","shortName":"APP","name":"App"}]`
			if s := q.URL.Query().Get("$skip"); s != "" && s != "0" {
				text = "[]"
			}
			_, _ = io.WriteString(w, text)
			return
		}
		_, _ = io.WriteString(w, `{"id":"4-1","idReadable":"APP-1","summary":"s","text":"old text","description":"old text","project":{"id":"0-1","shortName":"APP"}}`)
	}))
	defer srv.Close()
	home, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	tmp := filepath.Join(home, "tmp")
	if err := os.Mkdir(tmp, 0o700); err != nil {
		t.Fatal(err)
	}
	script := "#!/bin/sh\n" + strings.ReplaceAll(editor, "WAIT", `touch "$HOME/open"; while [ ! -e "$HOME/close" ]; do sleep 0.02; done`)
	program := filepath.Join(home, "editor")
	if err := os.WriteFile(program, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), time.Minute)
	defer cancel()
	// Ctrl-C reaches the shell too, which has to live on to tell the rest.
	cmd := exec.CommandContext(ctx, "script", "-qec", "trap : INT; '"+bin+"' "+command+"; echo EXIT=$?.", os.DevNull)
	cmd.Dir = home
	cmd.Env = []string{
		"HOME=" + home, "TMPDIR=" + tmp, "PATH=" + os.Getenv("PATH"), "TERM=dumb", "SHELL=/bin/sh",
		"DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus", "XDG_RUNTIME_DIR=" + home,
		"YTRACK_HOST=" + srv.URL, "YTRACK_TOKEN=" + fakeToken, "YTRACK_NO_UPDATE_NOTIFIER=1", "YTRACK_EDITOR=" + program,
	}
	keys, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	var shown screen
	cmd.Stdout, cmd.Stderr = &shown, &shown
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	shows := func(name string) func() bool {
		return func() bool {
			_, err := os.Stat(filepath.Join(home, name))
			return err == nil
		}
	}
	ended := func() bool { return strings.Contains(shown.String(), "EXIT=") }
	if typed != "" {
		waitFor(t, "the question", func() bool { return strings.Contains(shown.String(), "(y/N)") })
		if _, err := io.WriteString(keys, typed); err != nil {
			t.Fatal(err)
		}
	}
	waitFor(t, "the editor", shows("open"))
	before := len(shown.String())
	pid := processIn(t, bin, home)
	closeEditor := func() {
		if err := os.WriteFile(filepath.Join(home, "close"), nil, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	signal := func() {
		if sig == 0 {
			_, err = keys.Write([]byte{3})
		} else {
			err = syscall.Kill(pid, sig)
		}
		// It may have ended, though the shell has not said so yet.
		if err != nil && !errors.Is(err, syscall.ESRCH) && !ended() {
			t.Fatal(err)
		}
	}
	if c.inRequest {
		closeEditor()
		select {
		case <-waiting:
		case <-ctx.Done():
			t.Fatalf("nothing was sent:\n%s", &shown)
		}
	}
	if c.status == 0 {
		signal()
		settled(t, pid)
	}
	if twice {
		waitFor(t, "the end after another signal", func() bool {
			if !ended() {
				signal()
			}
			return ended()
		})
	}
	closeEditor()
	waitFor(t, "the end of "+bin, ended)
	_ = keys.Close()
	_ = cmd.Wait()

	text := strings.NewReplacer("\r", "", "^C", "", bin, "YTRACK", home, "HOME", srv.URL, "http://fake", strings.TrimPrefix(srv.URL, "http://"), "fake").Replace(shown.String()[before:])
	text, code, _ := strings.Cut(text, "EXIT=")
	r.code, _, _ = strings.Cut(code, ".")
	r.screen = shellNote.ReplaceAllString(draftName.ReplaceAllString(text, "${1}N"), "")
	files, err := os.ReadDir(tmp)
	if err != nil {
		t.Fatal(err)
	}
	for _, f := range files {
		text, err := os.ReadFile(filepath.Join(tmp, f.Name()))
		if err != nil {
			t.Fatal(err)
		}
		r.left = append(r.left, fmt.Sprintf("%s: %q", draftName.ReplaceAllString(f.Name(), "${1}N"), text))
	}
	slices.Sort(r.left)
	mu.Lock()
	defer mu.Unlock()
	return r
}

const save = `printf 'my long text\n' > "$1"; `

// editing are the commands that open an editor.
var editing = []struct{ name, command, typed string }{
	{"comment", "issue comment APP-1 --editor", ""},
	{"comment edit", "issue comment edit APP-1 4-1 --editor", ""},
	{"create", "issue create -p APP -s title --editor", ""},
	// The questions handle signals themselves until the editor opens.
	{"create after a question", "issue create -p APP -s title", "y\n"},
	{"edit", "issue edit APP-1 --editor", ""},
}

// compareEditor runs a case with both builds. When the user wrote something,
// it must be in a file, and unless the command was killed the screen says where.
func compareEditor(t *testing.T, b twoBuilds, c editorCase, killed bool) {
	t.Helper()
	want, got := c.run(t, b.golang), c.run(t, b.rust)
	if fmt.Sprintf("%+v", got) != fmt.Sprintf("%+v", want) {
		t.Errorf("got:\n%+v\nwant:\n%+v", got, want)
	}
	for _, r := range []editorRun{want, got} {
		if !strings.Contains(c.editor, save) {
			if strings.Contains(r.screen, "saved in") || !killed && len(r.left) > 0 {
				t.Errorf("nothing was written, but there is a draft: %+v", r)
			}
			continue
		}
		if len(r.left) != 1 || !strings.Contains(r.left[0], "my long text") {
			t.Errorf("the text is not in one file: %+v", r)
		}
		if !killed && !strings.Contains(r.screen, "your text is saved in HOME/tmp/ytrack-N.md\n") {
			t.Errorf("it does not say where the text is: %+v", r)
		}
	}
}

// TestParityInterruptedEditor signals every command that opens an editor while
// it is open and while the text is sent.
func TestParityInterruptedEditor(t *testing.T) {
	b := builds(t)
	if _, err := exec.LookPath("script"); err != nil {
		t.Skip("script is not installed")
	}
	// Each sets its trap before WAIT tells that the editor is open.
	const stays, dies = "saves and survives", "saves and dies of Ctrl-C"
	editors := []struct{ name, script string }{
		{stays, `trap "" INT TERM; ` + save + "WAIT"},
		{dies, save + "WAIT"},
		{"saves and exits with 130 on Ctrl-C", `trap "exit 130" INT; ` + save + "WAIT"},
		{"dies of Ctrl-C", "WAIT"},
		{"saves after the signal", `trap "" INT; WAIT; ` + save},
		{"saves and fails", `trap "" INT; ` + save + "WAIT; exit 3"},
		{"saves nothing", `trap "" INT; WAIT; : > "$1"`},
		{"changes nothing", `trap "" INT; WAIT`},
	}
	signals := []struct {
		name  string
		sig   syscall.Signal
		twice bool
	}{
		{"Ctrl-C", 0, false},
		{"SIGTERM", syscall.SIGTERM, false},
		{"SIGHUP", syscall.SIGHUP, false},
		{"Ctrl-C twice", 0, true},
		{"SIGTERM twice", syscall.SIGTERM, true},
	}
	for _, c := range editing {
		for _, s := range signals {
			killed := s.twice || s.sig == syscall.SIGHUP
			for _, e := range editors {
				if s.twice && e.name != stays || killed && e.name != stays && e.name != dies {
					continue // the command ends before the editor does
				}
				t.Run(c.name+"/"+e.name+"/"+s.name, func(t *testing.T) {
					t.Parallel()
					compareEditor(t, b, editorCase{command: c.command, typed: c.typed, editor: e.script, sig: s.sig, twice: s.twice}, killed)
				})
			}
			if !s.twice {
				t.Run(c.name+"/sending/"+s.name, func(t *testing.T) {
					t.Parallel()
					compareEditor(t, b, editorCase{command: c.command, typed: c.typed, editor: save + "WAIT", sig: s.sig, inRequest: true}, killed)
				})
			}
		}
	}
}

// TestParityRefusedText answers the text from the editor with errors, and
// with success, after which no file may be left.
func TestParityRefusedText(t *testing.T) {
	b := builds(t)
	if _, err := exec.LookPath("script"); err != nil {
		t.Skip("script is not installed")
	}
	for _, c := range editing {
		for _, status := range []int{-1, 400, 401, 403, 404, 409, 500} {
			t.Run(fmt.Sprintf("%s/%d", c.name, status), func(t *testing.T) {
				t.Parallel()
				compareEditor(t, b, editorCase{command: c.command, typed: c.typed, editor: save + "WAIT", status: status}, false)
			})
		}
		t.Run(c.name+"/sent", func(t *testing.T) {
			t.Parallel()
			e := editorCase{command: c.command, typed: c.typed, editor: save + "WAIT", status: http.StatusOK}
			want, got := e.run(t, b.golang), e.run(t, b.rust)
			if fmt.Sprintf("%+v", got) != fmt.Sprintf("%+v", want) {
				t.Errorf("got:\n%+v\nwant:\n%+v", got, want)
			}
			if got.code != "0" || len(got.left) > 0 || !strings.Contains(strings.Join(got.posts, ""), "my long text") {
				t.Errorf("after success: %+v", got)
			}
		})
	}
}

// TestParityInterruptedFeedback stops `ytrack feedback` at a question after
// something was typed. Go only ends at a second Ctrl-C, without a word, but
// keeps the text too.
func TestParityInterruptedFeedback(t *testing.T) {
	if _, err := exec.LookPath("script"); err != nil {
		t.Skip("script is not installed")
	}
	const kept = "Title: slow\nWhat happened? it hangs\n"
	for _, c := range []struct {
		name, answers, question string
	}{
		{"at a question", "slow\nit hangs\n", "What did you expect?"},
		{"at the confirmation", "slow\nit hangs\n\n\n", "(y/N)"},
	} {
		for _, build := range []string{"rust", "go"} {
			t.Run(c.name+"/"+build, func(t *testing.T) {
				h := newFeedbackHome(t)
				bin := map[string]string{"rust": h.rust, "go": h.golang}[build]
				ctx, cancel := context.WithTimeout(t.Context(), time.Minute)
				defer cancel()
				cmd := exec.CommandContext(ctx, "script", "-qec", "trap : INT; '"+bin+"' feedback; echo EXIT=$?.", os.DevNull)
				cmd.Dir, cmd.Env = h.dir, append(h.env(), "PATH="+os.Getenv("PATH"), "SHELL=/bin/sh", "TERM=dumb")
				keys, err := cmd.StdinPipe()
				if err != nil {
					t.Fatal(err)
				}
				var shown screen
				cmd.Stdout, cmd.Stderr = &shown, &shown
				if err := cmd.Start(); err != nil {
					t.Fatal(err)
				}
				if _, err := io.WriteString(keys, c.answers); err != nil {
					t.Fatal(err)
				}
				waitFor(t, c.question, func() bool { return strings.Contains(shown.String(), c.question) })
				waitFor(t, "the end", func() bool {
					if strings.Contains(shown.String(), "EXIT=") {
						return true
					}
					_, _ = keys.Write([]byte{3})
					return false
				})
				_ = keys.Close()
				_ = cmd.Wait()
				if build == "rust" {
					_, after, _ := strings.Cut(h.clean(strings.ReplaceAll(shown.String(), "\r\n", "\n")), c.question)
					want := "\n! the feedback was not sent; your text is saved in " + h.home + "/SAVED\ncancelled\nEXIT=2."
					if !strings.Contains(after, want) {
						t.Errorf("the screen lacks %q:\n%s", want, after)
					}
				}
				if left := h.sent(t); len(left) != 1 || !strings.HasSuffix(left[0], kept) {
					t.Errorf("kept %q, want %q", left, kept)
				}
			})
		}
	}
}
