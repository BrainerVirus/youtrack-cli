package upgrade_test

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

// fakeHelperEnv makes this test binary act as a ytrack-verify helper that
// misbehaves in the named way (see TestMain).
const fakeHelperEnv = "YTRACK_TEST_FAKE_VERIFY_HELPER"

func TestMain(m *testing.M) {
	if mode := os.Getenv(fakeHelperEnv); mode != "" {
		os.Exit(fakeHelper(mode, os.Args[1:]))
	}
	os.Exit(m.Run())
}

func fakeHelper(mode string, args []string) int {
	artifact := ""
	for i, a := range args {
		if a == "--artifact" && i+1 < len(args) {
			artifact = args[i+1]
		}
	}
	data, _ := os.ReadFile(artifact)
	switch mode {
	case "silent-success":
		return 0
	case "wrong-digest":
		fmt.Print(upgrade.VerifiedLine(append(data, 'x')))
		return 0
	case "confirm-then-fail":
		fmt.Print(upgrade.VerifiedLine(data))
		fmt.Fprintln(os.Stderr, "signature verification failed: boom")
		return 1
	case "refuse":
		fmt.Fprintln(os.Stderr, "signature verification failed: certificate identity mismatch")
		return 1
	case "confirm":
		fmt.Print(upgrade.VerifiedLine(data))
		return 0
	}
	return 3
}

func newFakeHelper(t *testing.T, mode string) *upgrade.Helper {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv(fakeHelperEnv, mode)
	return &upgrade.Helper{Path: exe}
}

func TestHelperAcceptsOnlyAConfirmation(t *testing.T) {
	ctx := context.Background()
	artifact := []byte("0123  ytrack_1.0.0_linux_amd64.tar.gz\n")

	t.Run("given a helper that confirms this artifact's digest, it verifies", func(t *testing.T) {
		if err := newFakeHelper(t, "confirm").Verify(ctx, []byte("{}"), artifact); err != nil {
			t.Fatal(err)
		}
	})
	for _, mode := range []string{"silent-success", "wrong-digest", "confirm-then-fail", "refuse"} {
		t.Run("given a helper that answers "+mode+", it refuses", func(t *testing.T) {
			err := newFakeHelper(t, mode).Verify(ctx, []byte("{}"), artifact)
			if err == nil || !strings.HasPrefix(err.Error(), "signature verification failed: ") {
				t.Fatalf("err = %v, want a signature failure", err)
			}
			if mode == "refuse" && !strings.HasSuffix(err.Error(), ": certificate identity mismatch") {
				t.Errorf("err = %v, want the helper's reason once", err)
			}
		})
	}
	t.Run("given a helper that does not exist, it refuses", func(t *testing.T) {
		h := &upgrade.Helper{Path: filepath.Join(t.TempDir(), "ytrack-verify")}
		if err := h.Verify(ctx, []byte("{}"), artifact); err == nil {
			t.Fatal("verified without a helper")
		}
	})
}

func TestEmbeddedVerifierWithoutBlob(t *testing.T) {
	if upgrade.HasVerifier() {
		t.Skip("this test binary embeds the helper")
	}
	err := upgrade.Embedded{Dir: t.TempDir()}.Verify(context.Background(), []byte("{}"), []byte("x"))
	if !errors.Is(err, upgrade.ErrNoVerifier) {
		t.Fatalf("err = %v, want ErrNoVerifier", err)
	}
}

func TestDownloaderWithoutVerifierRefuses(t *testing.T) {
	srv := upgradetest.NewServer(t, upgradetest.NewSigstore(t), &upgradetest.Release{Version: "1.1.0"})
	rel, err := (&update.Client{HTTP: srv.Client(), APIURL: srv.URL}).Latest(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	d := &upgrade.Downloader{HTTP: srv.Client(), GOOS: "linux", GOARCH: "amd64"}
	if _, err := d.Binary(context.Background(), rel); !errors.Is(err, upgrade.ErrRefused) {
		t.Fatalf("err = %v, want ErrRefused", err)
	}
}

// The real helper, built from cmd/ytrack-verify and run as ytrack runs it,
// on the v0.2.0 release's real signature, offline against the trusted root
// snapshot next to it.
func TestRealHelper(t *testing.T) {
	if testing.Short() {
		t.Skip("builds cmd/ytrack-verify")
	}
	exe := filepath.Join(t.TempDir(), upgrade.HelperName)
	if runtime.GOOS == "windows" {
		exe += ".exe"
	}
	build := exec.Command("go", "build", "-o", exe, "../../cmd/ytrack-verify")
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("go build: %v\n%s", err, out)
	}
	dir := filepath.Join("..", "sigverify", "testdata", "v0.2.0")
	read := func(name string) []byte {
		b, err := os.ReadFile(filepath.Join(dir, name))
		if err != nil {
			t.Fatal(err)
		}
		return b
	}
	bundle, checksums := read("ytrack_0.2.0_checksums.txt.sigstore.json"), read("ytrack_0.2.0_checksums.txt")
	root, err := filepath.Abs(filepath.Join(dir, "trusted_root.json"))
	if err != nil {
		t.Fatal(err)
	}
	h := &upgrade.Helper{Path: exe, Args: []string{"--trusted-root", root}}

	t.Run("given the v0.2.0 release signature, it verifies", func(t *testing.T) {
		if err := h.Verify(context.Background(), bundle, checksums); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("given a changed checksums file, it refuses", func(t *testing.T) {
		tampered := bytes.Replace(checksums, []byte("linux_amd64"), []byte("linux_arm64"), 1)
		if err := h.Verify(context.Background(), bundle, tampered); err == nil {
			t.Fatal("a tampered checksums file verified")
		}
	})
}
