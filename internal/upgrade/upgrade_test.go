package upgrade_test

import (
	"bytes"
	"context"
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

func TestChecksums(t *testing.T) {
	sums := []byte("" +
		"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ytrack_1.0.0_darwin_arm64.tar.gz\n" +
		"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08  ytrack_1.0.0_linux_amd64.tar.gz\n")
	want, err := upgrade.ExpectedSHA256(sums, "ytrack_1.0.0_linux_amd64.tar.gz")
	if err != nil {
		t.Fatal(err)
	}
	if err := upgrade.CheckSHA256([]byte("test"), want); err != nil {
		t.Errorf("given the listed file, it matches: %v", err)
	}
	if err := upgrade.CheckSHA256([]byte("tampered"), want); err == nil {
		t.Error("given a different file, it should not match")
	}
	if _, err := upgrade.ExpectedSHA256(sums, "ytrack_1.0.0_windows_amd64.zip"); err == nil {
		t.Error("given an unlisted file, it should fail")
	}
}

func TestDownloaderBinary(t *testing.T) {
	s := upgradetest.NewSigstore(t)
	newDownloader := func(srv *upgradetest.Server, goos, goarch string) *upgrade.Downloader {
		return &upgrade.Downloader{HTTP: srv.Client(), Verifier: s.Verifier(), GOOS: goos, GOARCH: goarch}
	}
	release := func(t *testing.T, srv *upgradetest.Server) *update.Release {
		t.Helper()
		rel, err := (&update.Client{HTTP: srv.Client(), APIURL: srv.URL}).Latest(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		return rel
	}

	for _, p := range []string{"linux/arm64", "darwin/amd64", "windows/amd64"} {
		t.Run("given a signed release, it returns the "+p+" binary", func(t *testing.T) {
			rel := &upgradetest.Release{Version: "1.1.0"}
			srv := upgradetest.NewServer(t, s, rel)
			goos, goarch, _ := strings.Cut(p, "/")
			bin, err := newDownloader(srv, goos, goarch).Binary(context.Background(), release(t, srv))
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(bin, rel.BinaryFor(p)) {
				t.Errorf("binary = %q", bin)
			}
		})
	}

	for name, rel := range map[string]*upgradetest.Release{
		"a wrong checksum":            {Version: "1.1.0", WrongChecksums: true},
		"a signature over other data": {Version: "1.1.0", SignOther: true},
		"a signature by another repo": {Version: "1.1.0", Subject: "https://github.com/evil/fork/.github/workflows/release.yml@refs/tags/v1.1.0"},
		"no signature":                {Version: "1.1.0", Unsigned: true},
	} {
		t.Run("given "+name+", it refuses", func(t *testing.T) {
			srv := upgradetest.NewServer(t, s, rel)
			_, err := newDownloader(srv, "linux", "amd64").Binary(context.Background(), release(t, srv))
			if !errors.Is(err, upgrade.ErrRefused) {
				t.Fatalf("err = %v, want ErrRefused", err)
			}
		})
	}

	t.Run("given a bad signature, it does not download the archive", func(t *testing.T) {
		srv := upgradetest.NewServer(t, s, &upgradetest.Release{Version: "1.1.0", SignOther: true})
		_, _ = newDownloader(srv, "linux", "amd64").Binary(context.Background(), release(t, srv))
		for _, p := range srv.Requests() {
			if strings.HasSuffix(p, ".tar.gz") {
				t.Errorf("downloaded %s before the signature check passed", p)
			}
		}
	})

	t.Run("given a platform without a build, it says so", func(t *testing.T) {
		srv := upgradetest.NewServer(t, s, &upgradetest.Release{Version: "1.1.0"})
		_, err := newDownloader(srv, "plan9", "386").Binary(context.Background(), release(t, srv))
		if err == nil || !strings.Contains(err.Error(), "plan9/386") {
			t.Fatalf("err = %v", err)
		}
	})
}

func TestReplaceExecutable(t *testing.T) {
	t.Run("given a binary, it is replaced and keeps its mode", func(t *testing.T) {
		exe := filepath.Join(t.TempDir(), "ytrack")
		if err := os.WriteFile(exe, []byte("old"), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := upgrade.ReplaceExecutable(exe, []byte("new"), nil); err != nil {
			t.Fatal(err)
		}
		if b, _ := os.ReadFile(exe); string(b) != "new" {
			t.Errorf("content = %q", b)
		}
		if runtime.GOOS != "windows" {
			if fi, _ := os.Stat(exe); fi.Mode().Perm() != 0o755 {
				t.Errorf("mode = %v", fi.Mode().Perm())
			}
		}
		entries, _ := os.ReadDir(filepath.Dir(exe))
		for _, e := range entries {
			if strings.Contains(e.Name(), ".new-") {
				t.Errorf("left a temp file %s", e.Name())
			}
		}
	})
	t.Run("given a missing binary, it fails", func(t *testing.T) {
		if err := upgrade.ReplaceExecutable(filepath.Join(t.TempDir(), "nope"), []byte("new"), nil); err == nil {
			t.Fatal("want an error")
		}
	})
}
