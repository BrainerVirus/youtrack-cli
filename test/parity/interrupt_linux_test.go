//go:build linux

package parity

import (
	"context"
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

// interruptEditor runs a command on a pseudo-terminal, signals it while its
// editor is open, lets the editor end and tells what is left. With twice the
// signal is repeated until the command ends, before the editor does.
func interruptEditor(t *testing.T, bin, command, typed, editor string, sig syscall.Signal, twice bool) editorRun {
	t.Helper()
	var mu sync.Mutex
	var r editorRun
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, q *http.Request) {
		body, _ := io.ReadAll(q.Body)
		if q.Method != http.MethodGet {
			mu.Lock()
			r.posts = append(r.posts, q.Method+" "+q.URL.Path+" "+string(body))
			mu.Unlock()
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
	if err := os.WriteFile(program, []byte(script), 0o700); err != nil { //nolint:gosec // it has to run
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
	signal := func() {
		if sig == 0 {
			_, err = keys.Write([]byte{3})
		} else {
			err = syscall.Kill(pid, sig)
		}
		if err != nil && !ended() {
			t.Fatal(err)
		}
	}
	signal()
	time.Sleep(300 * time.Millisecond)
	if twice {
		waitFor(t, "the end after another signal", func() bool {
			if !ended() {
				signal()
			}
			return ended()
		})
	}
	if err := os.WriteFile(filepath.Join(home, "close"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	waitFor(t, "the end of "+bin, ended)
	_ = keys.Close()
	_ = cmd.Wait()

	text := strings.NewReplacer("\r", "", "^C", "", bin, "YTRACK", home, "HOME", srv.URL, "http://fake").Replace(shown.String()[before:])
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

// TestParityInterruptedEditor signals every command that opens an editor while
// it is open. A comment survives the signal, whatever the editor makes of it.
func TestParityInterruptedEditor(t *testing.T) {
	b := builds(t)
	if _, err := exec.LookPath("script"); err != nil {
		t.Skip("script is not installed")
	}
	const save = `printf 'my long text\n' > "$1"; `
	editors := []struct{ name, script string }{
		{"saves and survives", `trap "" INT TERM; ` + save + "WAIT"},
		{"saves and ends on Ctrl-C", save + "WAIT"},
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
	for _, c := range []struct{ name, command, typed string }{
		{"comment", "issue comment APP-1 --editor", ""},
		{"comment edit", "issue comment edit APP-1 4-1 --editor", ""},
		{"create", "issue create -p APP -s title --editor", ""},
		// The questions handle signals themselves until the editor opens.
		{"create after a question", "issue create -p APP -s title", "y\n"},
		{"edit", "issue edit APP-1 --editor", ""},
	} {
		for _, e := range editors {
			for _, s := range signals {
				if s.twice && e.name != editors[0].name {
					continue // the command ends before the editor does
				}
				t.Run(c.name+"/"+e.name+"/"+s.name, func(t *testing.T) {
					t.Parallel()
					want := interruptEditor(t, b.golang, c.command, c.typed, e.script, s.sig, s.twice)
					got := interruptEditor(t, b.rust, c.command, c.typed, e.script, s.sig, s.twice)
					if fmt.Sprintf("%+v", got) != fmt.Sprintf("%+v", want) {
						t.Errorf("got:\n%+v\nwant:\n%+v", got, want)
					}
					if len(want.posts) > 0 {
						t.Errorf("Go sent %q after the signal", want.posts)
					}
					if strings.HasPrefix(c.name, "comment") && e.name == editors[0].name && !strings.Contains(strings.Join(want.left, ""), "my long text") {
						t.Errorf("Go lost the text: %+v", want)
					}
				})
			}
		}
	}
}
