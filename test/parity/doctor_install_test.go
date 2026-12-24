package parity

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
)

// installs holds both builds as releases, for tests that look at where the
// binary is and what kind it is.
var installs struct {
	once sync.Once
	dir  string
	err  error
}

func TestMain(m *testing.M) {
	code := m.Run()
	if installs.dir != "" {
		_ = os.RemoveAll(installs.dir)
	}
	os.Exit(code)
}

// install puts a build at path, as installed there. PARITY_GO has no release
// verifier, as after `go install`, and says so; a Rust build always has one.
// So this Go build is made here, at the version of the Rust one, with a
// verifier embedded: a stand-in, because nothing here upgrades.
func install(t *testing.T, golang bool, path string) {
	t.Helper()
	rust := builds(t).rust
	installs.once.Do(func() { installs.dir, installs.err = makeInstalls(t, rust) })
	if installs.err != nil {
		t.Fatal(installs.err)
	}
	from := filepath.Join(installs.dir, "rust")
	if golang {
		from = filepath.Join(installs.dir, "go")
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Link(from, path); err != nil {
		t.Fatal(err)
	}
}

func makeInstalls(t *testing.T, rust string) (string, error) {
	t.Helper()
	dir, err := os.MkdirTemp("", "ytrack-parity-")
	if err != nil {
		return "", err
	}
	said, err := exec.CommandContext(t.Context(), rust, "version").Output()
	words := strings.Fields(string(said))
	if err != nil || len(words) < 3 {
		return dir, fmt.Errorf("%s version: %q, %w", rust, said, err)
	}
	root, err := filepath.Abs("../..")
	if err != nil {
		return dir, err
	}
	blob := filepath.Join(dir, "verifier")
	name := fmt.Sprintf("ytrack-verify_%s_%s.gz", runtime.GOOS, runtime.GOARCH)
	overlay, err := json.Marshal(map[string]any{"Replace": map[string]string{
		filepath.Join(root, "internal/upgrade/verifierblob", name): blob,
	}})
	if err != nil {
		return dir, err
	}
	err = errors.Join(
		os.WriteFile(blob, []byte("a stand-in"), 0o600),
		os.WriteFile(filepath.Join(dir, "overlay"), overlay, 0o600),
	)
	if err != nil {
		return dir, err
	}
	// Where the Go implementation is once cmd/ytrack only installs the port.
	cli := "./cmd/ytrack-go"
	if _, err := os.Stat(filepath.Join(root, cli)); err != nil {
		cli = "./cmd/ytrack"
	}
	build := exec.CommandContext(t.Context(), "go", "build", "-tags", "verifierblob", "-overlay", filepath.Join(dir, "overlay"),
		"-ldflags", "-X github.com/BrainerVirus/youtrack-cli/internal/build.Version="+words[2], "-o", filepath.Join(dir, "go"), cli)
	build.Dir = root
	if out, err := build.CombinedOutput(); err != nil {
		return dir, fmt.Errorf("go build: %w\n%s", err, out)
	}
	return dir, copyProgram(rust, filepath.Join(dir, "rust"))
}

func copyProgram(from, to string) error {
	in, err := os.Open(from)
	if err != nil {
		return err
	}
	defer func() { _ = in.Close() }()
	out, err := os.OpenFile(to, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o700)
	if err != nil {
		return err
	}
	_, err = io.Copy(out, in)
	return errors.Join(err, out.Close())
}
