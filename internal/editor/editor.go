// Package editor opens text in the user's editor, as git and gh do.
package editor

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"runtime"
	"strings"
	"syscall"

	"github.com/google/shlex"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
)

// Command returns the editor command line: $YTRACK_EDITOR, $GIT_EDITOR,
// $VISUAL or $EDITOR, else a platform default.
func Command() string {
	for _, k := range []string{"YTRACK_EDITOR", "GIT_EDITOR", "VISUAL", "EDITOR"} {
		if v := os.Getenv(k); v != "" {
			return v
		}
	}
	if runtime.GOOS == "windows" {
		return "notepad"
	}
	return "vi"
}

// split turns the editor command into arguments. A command that names an
// existing file is taken whole, so Windows paths and paths with spaces work
// without quoting; anything else is split like a shell would.
func split(command string) ([]string, error) {
	if st, err := os.Stat(command); err == nil && !st.IsDir() {
		return []string{command}, nil
	}
	args, err := shlex.Split(command)
	if err != nil || len(args) == 0 {
		return nil, fmt.Errorf("invalid editor command %q", command)
	}
	return args, nil
}

// endedByCtrlC reports whether Ctrl-C ended the editor. Then the user
// cancelled, whether or not ytrack has seen its own signal by now. A shell
// script reports 130 for a program in it.
func endedByCtrlC(err *exec.ExitError) bool {
	if ws, ok := err.Sys().(syscall.WaitStatus); ok && ws.Signaled() && ws.Signal() == syscall.SIGINT {
		return true
	}
	if runtime.GOOS == "windows" {
		return uint32(err.ExitCode()) == 0xC000013A //nolint:gosec // STATUS_CONTROL_C_EXIT, an unsigned code
	}
	return err.ExitCode() == 130
}

func trimEnd(s string) string { return strings.TrimRight(s, " \t\r\n") }

// worthKeeping reports whether a user would miss text, written over initial.
func worthKeeping(text, initial string) bool {
	return strings.TrimSpace(text) != "" && trimEnd(text) != trimEnd(initial)
}

// Edit writes initial to a temporary file whose name ends in suffix, runs
// command (split like a shell would, with the file appended) and returns the
// file's content after the editor exits, without blank space at its end. The
// editor reads in and writes to out, which should be the terminal.
//
// When the file holds something the user wrote it stays, also if the editor
// failed, and kept is its path: the caller removes it once the text is safe.
// An editor that Ctrl-C ended is clierr.ErrCancel.
func Edit(command, suffix, initial string, in io.Reader, out io.Writer) (text, kept string, err error) {
	args, err := split(command)
	if err != nil {
		return "", "", err
	}
	f, err := os.CreateTemp("", "ytrack-*"+suffix)
	if err != nil {
		return "", "", err
	}
	path := f.Name()
	defer func() {
		if kept == "" {
			_ = os.Remove(path)
		}
	}()
	if _, err := f.WriteString(initial); err != nil {
		_ = f.Close()
		return "", "", err
	}
	if err := f.Close(); err != nil {
		return "", "", err
	}

	cmd := exec.Command(args[0], append(args[1:], path)...) //nolint:gosec // running the user's chosen editor is the feature
	cmd.Stdin, cmd.Stdout, cmd.Stderr = in, out, out
	runErr := cmd.Run()
	b, err := os.ReadFile(path)
	if err == nil && worthKeeping(string(b), initial) || err != nil && !errors.Is(err, fs.ErrNotExist) {
		kept = path
	}
	if runErr != nil {
		exitErr, ok := errors.AsType[*exec.ExitError](runErr)
		switch {
		case !ok:
			return "", kept, fmt.Errorf("running editor %q: %w", args[0], runErr)
		case endedByCtrlC(exitErr):
			return "", kept, clierr.ErrCancel
		}
		return "", kept, fmt.Errorf("editor %q exited with status %d", args[0], exitErr.ExitCode())
	}
	if err != nil {
		return "", kept, err
	}
	return trimEnd(string(b)), kept, nil
}
