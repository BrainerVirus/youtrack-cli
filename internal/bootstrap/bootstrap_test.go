package bootstrap

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"net/http"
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

const old = "the program go install built"

// installer is an Installer of version against a server with releases, and the
// path of the program it replaces.
func installer(t *testing.T, version string, releases ...*upgradetest.Release) (i *Installer, exe string, log *bytes.Buffer) {
	t.Helper()
	sig := upgradetest.NewSigstore(t)
	srv := upgradetest.NewServer(t, sig, releases...)
	exe = filepath.Join(t.TempDir(), "ytrack")
	if err := os.WriteFile(exe, []byte(old), 0o755); err != nil {
		t.Fatal(err)
	}
	log = &bytes.Buffer{}
	i = New(version, log)
	i.Platform = "linux/amd64"
	i.Releases = &update.Client{HTTP: srv.Client(), APIURL: srv.URL, UserAgent: "test"}
	i.Verifier = sig.Verifier()
	return i, exe, log
}

// program is a ytrack that says it is version.
func program(version string) func(string) []byte {
	return func(string) []byte { return []byte("#!/bin/sh\necho 'ytrack version " + version + "'\n") }
}

func content(t *testing.T, path string) string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func TestInstall(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("the fake release is a shell script")
	}
	rel := &upgradetest.Release{Version: "1.2.0", Binary: program("1.2.0")}
	i, exe, log := installer(t, "1.2.0", rel, &upgradetest.Release{Version: "1.3.0", Binary: program("1.3.0")})
	if err := i.Install(exe); err != nil {
		t.Fatal(err)
	}
	if got, want := content(t, exe), string(rel.BinaryFor("linux/amd64")); got != want {
		t.Errorf("installed %q, want %q", got, want)
	}
	if got := log.String(); got != "Finishing the installation of ytrack 1.2.0...\n" {
		t.Errorf("printed %q", got)
	}
}

func TestInstallLeavesTheProgramWhenItCannotFinish(t *testing.T) {
	release := func(change func(r *upgradetest.Release)) *upgradetest.Release {
		r := &upgradetest.Release{Version: "1.2.0", Binary: program("1.2.0")}
		change(r)
		return r
	}
	for _, c := range []struct {
		name, version, platform string
		release                 *upgradetest.Release
		want                    string
	}{
		{"not published yet", "1.4.0", "", release(func(*upgradetest.Release) {}), "takes some minutes to appear"},
		{"no build for the system", "1.2.0", "freebsd/amd64", release(func(*upgradetest.Release) {}), "no ytrack release for freebsd/amd64; build it with cargo"},
		{"a development build", "1.2.0-3-gabc1234", "", release(func(*upgradetest.Release) {}), "development build"},
		{"unsigned", "1.2.0", "", release(func(r *upgradetest.Release) { r.Unsigned = true }), "no signature"},
		{"other checksums signed", "1.2.0", "", release(func(r *upgradetest.Release) { r.SignOther = true }), "signature"},
		{"another archive than signed", "1.2.0", "", release(func(r *upgradetest.Release) { r.WrongChecksums = true }), "ytrack_1.2.0_linux_amd64.tar.gz"},
		{"a program of another version", "1.2.0", "", release(func(r *upgradetest.Release) { r.Binary = program("1.1.0") }), "does not name 1.2.0"},
	} {
		t.Run(c.name, func(t *testing.T) {
			if c.want == "does not name 1.2.0" && runtime.GOOS == "windows" {
				t.Skip("the fake release is a shell script")
			}
			i, exe, _ := installer(t, c.version, c.release)
			if c.platform != "" {
				i.Platform = c.platform
			}
			err := i.Install(exe)
			if err == nil || !strings.Contains(err.Error(), c.want) {
				t.Errorf("got %v, want an error with %q", err, c.want)
			}
			if got := content(t, exe); got != old {
				t.Errorf("the program became %q", got)
			}
			if left, _ := os.ReadDir(filepath.Dir(exe)); len(left) != 1 {
				t.Errorf("left files behind: %v", left)
			}
		})
	}
}

func TestInstallKeepsAProgramInstalledMeanwhile(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("the fake release is a shell script")
	}
	i, exe, _ := installer(t, "1.2.0", &upgradetest.Release{Version: "1.2.0", Binary: program("1.2.0")})
	const newer = "ytrack 1.3.0"
	verifier := i.Verifier
	i.Verifier = upgrade.VerifierFunc(func(ctx context.Context, bundle, artifact []byte) error {
		// As every installer does: a new file takes the old one's name.
		if err := os.WriteFile(exe+".tmp", []byte(newer), 0o755); err != nil {
			return err
		}
		if err := os.Rename(exe+".tmp", exe); err != nil {
			return err
		}
		return verifier.Verify(ctx, bundle, artifact)
	})
	if err := i.Install(exe); err != nil {
		t.Errorf("got %v; the caller must run what is there now", err)
	}
	if got := content(t, exe); got != newer {
		t.Errorf("the newer program became %q", got)
	}
}

func TestAFailedFetchIsTriedAgain(t *testing.T) {
	for _, c := range []struct{ fails, calls int }{{0, 1}, {2, 3}, {5, 3}} {
		calls := 0
		_, err := again(3, 0, func() (int, error) {
			if calls++; calls <= c.fails {
				return 0, errors.New("access denied")
			}
			return 1, nil
		})
		if calls != c.calls || (err != nil) != (c.fails >= 3) {
			t.Errorf("%d failures: %d calls, %v", c.fails, calls, err)
		}
	}
}

// another answers a request for one release with another one.
type another struct{ http.RoundTripper }

func (a another) RoundTrip(r *http.Request) (*http.Response, error) {
	r = r.Clone(r.Context())
	r.URL.Path = strings.Replace(r.URL.Path, "/tags/v1.2.0", "/tags/v1.3.0", 1)
	return a.RoundTripper.RoundTrip(r)
}

func TestInstallRefusesAnotherReleaseThanItsOwn(t *testing.T) {
	i, exe, _ := installer(t, "1.2.0", &upgradetest.Release{Version: "1.3.0", Binary: program("1.3.0")})
	i.Releases.HTTP.Transport = another{i.Releases.HTTP.Transport}
	err := i.Install(exe)
	if err == nil || !strings.Contains(err.Error(), "asked for release v1.2.0 and got v1.3.0") {
		t.Errorf("got %v", err)
	}
	if got := content(t, exe); got != old {
		t.Errorf("the program became %q", got)
	}
}

func TestTheSignatureCheckCanBeCancelled(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if err := exactTag("v0.10.1").Verify(ctx, nil, nil); !errors.Is(err, context.Canceled) {
		t.Errorf("got %v", err)
	}
}

func TestACancelledCheckDoesNotWait(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	hang := make(chan struct{})
	defer close(hang)
	err := untilDone(ctx, func() error { cancel(); <-hang; return nil })
	if !errors.Is(err, context.Canceled) {
		t.Errorf("got %v", err)
	}
}

// The real v0.10.1 checksums and their signature.
func TestOnlyTheSignatureOfItsOwnTagIsAccepted(t *testing.T) {
	dir := filepath.Join("..", "..", "test", "upgrade", "testdata", "release")
	sums := []byte(content(t, filepath.Join(dir, "good.txt")))
	bundle := []byte(content(t, filepath.Join(dir, "good.json")))
	verify := func(tag string, sums []byte) error { return exactTag(tag).Verify(context.Background(), bundle, sums) }
	if err := verify("v0.10.1", sums); err != nil {
		t.Errorf("the real signature was refused: %v", err)
	}
	for _, tag := range []string{"v0.10.2", "v0.10.10", "v0x10.1", "v0.10", "v0.1"} {
		if verify(tag, sums) == nil {
			t.Errorf("v0.10.1's signature was accepted for %s", tag)
		}
	}
	if verify("v0.10.1", append([]byte("x"), sums...)) == nil {
		t.Error("altered checksums were accepted")
	}
}

// Run ends this process, so a copy of the test binary calls it.
func TestRun(t *testing.T) {
	if exe := os.Getenv("BOOTSTRAP_RUN"); exe != "" {
		t.Fatal(Run(exe, []string{"-test.run=^TestExit$", "a b"}))
	}
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	out, code := runSelf(t, "TestRun", "BOOTSTRAP_RUN="+self, "BOOTSTRAP_EXIT=1")
	if code != 7 || !strings.Contains(out, "got a b") {
		t.Errorf("exit %d, output %q; want 7 and the argument", code, out)
	}
}

// TestExit is what TestRun runs.
func TestExit(*testing.T) {
	if os.Getenv("BOOTSTRAP_EXIT") != "" {
		fmt.Println("got", os.Args[len(os.Args)-1])
		os.Exit(7)
	}
}

func runSelf(t *testing.T, test string, env ...string) (out string, code int) {
	t.Helper()
	cmd := exec.Command(os.Args[0], "-test.run=^"+test+"$")
	cmd.Env = append(os.Environ(), env...)
	b, err := cmd.CombinedOutput()
	if _, ok := errors.AsType[*exec.ExitError](err); err != nil && !ok {
		t.Fatal(err)
	}
	return string(b), cmd.ProcessState.ExitCode()
}
