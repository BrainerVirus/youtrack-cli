package editor

import (
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/clierr"
)

const modeEnv = "YTRACK_TEST_EDITOR_MODE"

// TestMain makes the test binary a stub editor when modeEnv is set. It writes
// the path it was given to $YTRACK_TEST_EDITOR_SEEN; then "append" appends
// " edited" to the file, "fail" exits 3, "ctrl-c" exits as Ctrl-C ends a
// program, and "write and fail" does what "append" does and exits 3.
func TestMain(m *testing.M) {
	if mode := os.Getenv(modeEnv); mode != "" && len(os.Args) > 1 && !strings.HasPrefix(os.Args[1], "-test.") {
		path := os.Args[len(os.Args)-1]
		if seen := os.Getenv("YTRACK_TEST_EDITOR_SEEN"); seen != "" {
			_ = os.WriteFile(seen, []byte(path), 0o600)
		}
		if mode == "fail" {
			os.Exit(3)
		}
		if mode == "ctrl-c" {
			if runtime.GOOS == "windows" {
				os.Exit(-1073741510) // STATUS_CONTROL_C_EXIT
			}
			os.Exit(130)
		}
		if mode == "nothing" {
			os.Exit(0)
		}
		b, err := os.ReadFile(path)
		if err != nil {
			os.Exit(2)
		}
		if err := os.WriteFile(path, append(b, " edited"...), 0o600); err != nil {
			os.Exit(2)
		}
		if mode == "write and fail" {
			os.Exit(3)
		}
		os.Exit(0)
	}
	os.Exit(m.Run())
}

func TestCommand(t *testing.T) {
	vars := []string{"YTRACK_EDITOR", "GIT_EDITOR", "VISUAL", "EDITOR"}
	for i, winner := range vars {
		t.Run("given "+winner+" and the variables after it, "+winner+" wins", func(t *testing.T) {
			for j, k := range vars {
				v := ""
				if j >= i {
					v = "ed-" + k
				}
				t.Setenv(k, v)
			}
			if got := Command(); got != "ed-"+winner {
				t.Errorf("Command() = %q", got)
			}
		})
	}
	t.Run("given none, it falls back to a platform editor", func(t *testing.T) {
		for _, k := range vars {
			t.Setenv(k, "")
		}
		if got := Command(); got != "vi" && got != "notepad" {
			t.Errorf("Command() = %q", got)
		}
	})
}

func TestSplit(t *testing.T) {
	t.Run("given the path of an existing file with spaces, it is taken whole", func(t *testing.T) {
		path := filepath.Join(t.TempDir(), "My Editor", `ed\it`)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, nil, 0o600); err != nil {
			t.Fatal(err)
		}
		if got, err := split(path); err != nil || !reflect.DeepEqual(got, []string{path}) {
			t.Errorf("split = %q, %v", got, err)
		}
	})
	t.Run("given a command with arguments, it splits it like a shell", func(t *testing.T) {
		got, err := split(`code --wait "--title=a b"`)
		if err != nil || !reflect.DeepEqual(got, []string{"code", "--wait", "--title=a b"}) {
			t.Errorf("split = %q, %v", got, err)
		}
	})
	t.Run("given a directory, it is not taken whole", func(t *testing.T) {
		dir := filepath.Join(t.TempDir(), "a b")
		if err := os.Mkdir(dir, 0o700); err != nil {
			t.Fatal(err)
		}
		if got, err := split(dir); err == nil && len(got) == 1 {
			t.Errorf("split = %q", got)
		}
	})
	t.Run("given an empty command, it fails", func(t *testing.T) {
		if _, err := split("  "); err == nil {
			t.Error("no error")
		}
	})
}

func TestEdit(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	seen := filepath.Join(t.TempDir(), "seen")
	t.Setenv("YTRACK_TEST_EDITOR_SEEN", seen)

	// edit runs the stub and returns what is left of its file, too.
	edit := func(t *testing.T, mode, initial string) (got, kept, left string, err error) {
		t.Helper()
		t.Setenv(modeEnv, mode)
		got, kept, err = Edit(exe, ".md", initial, strings.NewReader(""), &strings.Builder{})
		path, _ := os.ReadFile(seen)
		if !strings.HasSuffix(string(path), ".md") {
			t.Errorf("temp file %q lacks the suffix", path)
		}
		b, rerr := os.ReadFile(string(path))
		if (rerr == nil) != (kept != "") || kept != "" && kept != string(path) {
			t.Errorf("kept %q, but reading %s says %v", kept, path, rerr)
		}
		_ = os.Remove(string(path))
		return got, kept, string(b), err
	}

	t.Run("it hands the editor the initial text, returns what it saved and keeps the file", func(t *testing.T) {
		got, _, left, err := edit(t, "append", "draft")
		if err != nil || got != "draft edited" || left != "draft edited" {
			t.Fatalf("Edit = %q, %v; left %q", got, err, left)
		}
	})

	t.Run("given an editor that changes nothing, it removes the file", func(t *testing.T) {
		got, kept, _, err := edit(t, "nothing", "draft\n")
		if err != nil || got != "draft" || kept != "" {
			t.Fatalf("Edit = %q, %q, %v", got, kept, err)
		}
	})

	t.Run("given an editor that fails after saving, it keeps the file", func(t *testing.T) {
		_, _, left, err := edit(t, "write and fail", "draft")
		if err == nil || !strings.Contains(err.Error(), "exited with status 3") || left != "draft edited" {
			t.Errorf("err = %v; left %q", err, left)
		}
	})

	t.Run("given an editor that Ctrl-C ended, it is cancelled", func(t *testing.T) {
		if _, kept, _, err := edit(t, "ctrl-c", "draft"); !errors.Is(err, clierr.ErrCancel) || kept != "" {
			t.Errorf("err = %v, kept %q", err, kept)
		}
	})

	t.Run("given an editor that fails, it reports its exit status", func(t *testing.T) {
		t.Setenv(modeEnv, "fail")
		_, kept, err := Edit(exe, ".md", "", strings.NewReader(""), &strings.Builder{})
		if err == nil || !strings.Contains(err.Error(), "exited with status 3") || kept != "" {
			t.Errorf("err = %v, kept %q", err, kept)
		}
	})

	t.Run("given an editor that does not exist, it fails", func(t *testing.T) {
		_, _, err := Edit("ytrack-no-such-editor-xyz", ".md", "", strings.NewReader(""), &strings.Builder{})
		if err == nil || !strings.Contains(err.Error(), "running editor") {
			t.Errorf("err = %v", err)
		}
	})
}
