//go:build linux

package parity

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

// screen collects what a pseudo-terminal shows.
type screen struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (s *screen) Write(p []byte) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.buf.Write(p)
}

func (s *screen) String() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.buf.String()
}

// interruptAt runs a command on a pseudo-terminal, waits for question and then
// interrupts it: with Ctrl-C, or with sig when it is not 0. It returns the
// screen from the question on, the exit code and the terminal's settings after.
func (e authEnv) interruptAt(t *testing.T, bin, command, question string, sig syscall.Signal) (text, code, settings string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	defer cancel()
	// Ctrl-C reaches the shell too, which has to live on to tell the rest.
	line := "trap : INT; '" + bin + "' " + e.fill(command) + "; echo EXIT=$?; echo; stty -a"
	cmd := exec.CommandContext(ctx, "script", "-qec", line, os.DevNull)
	cmd.Dir = e.home
	cmd.Env = []string{
		"HOME=" + e.home, "PATH=" + os.Getenv("PATH"), "TERM=dumb", "SHELL=/bin/sh",
		"DBUS_SESSION_BUS_ADDRESS=" + e.bus, "XDG_RUNTIME_DIR=" + e.home, "YTRACK_BROWSER=true",
		"YTRACK_CONFIG_DIR=" + e.config(), "YTRACK_NO_UPDATE_NOTIFIER=1",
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
	waitFor(t, question, func() bool { return strings.Contains(shown.String(), question) })
	// The question is on screen just before the echo goes off.
	time.Sleep(200 * time.Millisecond)
	if sig == 0 {
		_, err = keys.Write([]byte{3})
	} else {
		err = syscall.Kill(processIn(t, bin, e.home), sig)
	}
	if err != nil {
		t.Fatal(err)
	}
	waitFor(t, "the end of "+bin, func() bool { return strings.Contains(shown.String(), "extproc") })
	_ = keys.Close()
	_ = cmd.Wait()
	_, after, _ := strings.Cut(strings.ReplaceAll(shown.String(), "\r\n", "\n"), question)
	text, after, _ = strings.Cut(after, "EXIT=")
	code, settings, _ = strings.Cut(after, "\n")
	return text, code, settings
}

// processIn finds the process that runs bin in the directory dir.
func processIn(t *testing.T, bin, dir string) int {
	t.Helper()
	found, err := filepath.Glob("/proc/[0-9]*")
	if err != nil {
		t.Fatal(err)
	}
	for _, p := range found {
		exe, _ := os.Readlink(p + "/exe")
		cwd, _ := os.Readlink(p + "/cwd")
		if exe == bin && cwd == dir {
			pid, err := strconv.Atoi(filepath.Base(p))
			if err != nil {
				t.Fatal(err)
			}
			return pid
		}
	}
	t.Fatalf("%s is not running in %s", bin, dir)
	return 0
}

// TestAuthInterrupt checks Ctrl-C and SIGTERM at a question and at the hidden
// token question: "cancelled", exit 2 and a terminal that echoes again.
func TestAuthInterrupt(t *testing.T) {
	goBin, ports := binaries(t)
	for _, tool := range []string{"script", "stty"} {
		if _, err := exec.LookPath(tool); err != nil {
			t.Skip(tool + " is not installed")
		}
	}
	const url, token = "YouTrack URL (e.g. https://acme.youtrack.cloud): ", "Paste your token: "
	login := "auth login --insecure-storage"
	for name, bin := range ports {
		for _, c := range []struct {
			name, cmd, question string
			sig                 syscall.Signal
			// asGo is set where the Go build ends at the first signal. At a
			// plain question it only does at the second.
			asGo bool
		}{
			{"Ctrl-C at a question", login, url, 0, false},
			{"SIGTERM at a question", login, url, syscall.SIGTERM, false},
			{"Ctrl-C at the token", login + " --host http://{A}", token, 0, true},
			{"SIGINT at the token", login + " --host http://{A}", token, syscall.SIGINT, true},
			{"SIGTERM at the token", login + " --host http://{A}", token, syscall.SIGTERM, false},
		} {
			t.Run(name+"/"+c.name, func(t *testing.T) {
				a, b := twoServers(t)
				bins := []string{bin}
				if c.asGo {
					bins = append(bins, goBin)
				}
				for _, bin := range bins {
					e := newAuthEnv(t, a, b, "unix:path=/nonexistent/bus")
					text, code, settings := e.interruptAt(t, bin, c.cmd, c.question, c.sig)
					// Where the terminal is not hidden it shows Ctrl-C as ^C.
					text = strings.TrimPrefix(text, "^C")
					if text != "cancelled\n" && text != "\ncancelled\n" || code != "2" {
						t.Errorf("%s: exit %s and %q", bin, code, text)
					}
					for _, want := range []string{" echo ", " icanon ", " isig "} {
						if !strings.Contains(strings.ReplaceAll(settings, "\n", " "), want) {
							t.Errorf("%s left the terminal without%s:\n%s", bin, want, settings)
						}
					}
				}
			})
		}
	}
}

// TestAuthNotUTF8 uses folder rules whose names are not UTF-8, which Go writes
// as !!binary, and changes the file with both builds.
func TestAuthNotUTF8(t *testing.T) {
	t.Parallel()
	goBin, ports := binaries(t)
	const folder = "caf\xe9"
	files := map[string]string{
		"hosts.yml": twoHosts + "    paths: [!!binary fi9jYWbpLyoq, ~/plain/**]\n", "credentials.yml": twoTokens,
		"../" + folder + "/deep/file": "", "../plain/file": "", "../caf\xe8/file": "", "../caf\xe8/deep\xe9/file": "",
		"config.yml": "timezone: UTC\n--- [\n",
	}
	status := ytrack("auth", "status", "--json", "host,active,resolvedBy,matchedPath,paths")
	steps := []step{
		status.in(folder), status.in(folder + "/deep"), status.in("plain"), status.in("caf\xe8"),
		ytrack("auth", "paths", "--json", "host,paths"),
		ytrack("auth", "paths", "add", "~/caf\xe8/deep\xe9/**", "/other/**", "--host", "{B}", "--json", "paths"),
		status.in("caf\xe8/deep\xe9"), status.in(folder),
		ytrack("auth", "switch", "--host", "{B}"),
		ytrack("auth", "paths", "remove", "~/caf\xe9/**", "--host", "{B}", "--json", "paths"),
		status.in(folder),
	}
	for name, bin := range ports {
		t.Run(name, func(t *testing.T) {
			compareFlow(t, goBin, bin, "unix:path=/nonexistent/bus", files, steps)
		})
	}
}
