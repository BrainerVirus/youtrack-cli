// Package bootstrap turns the program `go install` builds into the released
// ytrack of the same version.
package bootstrap

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/sigverify"
	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
)

const (
	repo = "https://github.com/" + update.Repo
	// limit covers the whole download, on a slow connection too.
	limit = 10 * time.Minute
)

// platforms are those with a release build (.github/workflows/build.yml).
var platforms = []string{"linux/amd64", "linux/arm64", "darwin/amd64", "darwin/arm64", "windows/amd64", "windows/arm64"}

// Installer replaces this program with the release of Version.
type Installer struct {
	Version  string
	Platform string // GOOS/GOARCH
	Log      io.Writer
	Releases *update.Client
	Verifier upgrade.Verifier
}

// New returns the Installer of the program built from version.
func New(version string, log io.Writer) *Installer {
	return &Installer{
		Version: version, Platform: runtime.GOOS + "/" + runtime.GOARCH, Log: log,
		Releases: &update.Client{HTTP: &http.Client{}, UserAgent: "ytrack/" + version, Token: update.DefaultToken},
		Verifier: exactTag("v" + version),
	}
}

// exactTag accepts checksums that this repository's release workflow signed
// for tag and no other.
func exactTag(tag string) upgrade.Verifier {
	verify := func(bundle, artifact []byte) error {
		root, err := again(3, 300*time.Millisecond, sigverify.PublicGoodTrustedRoot)
		if err != nil {
			return err
		}
		subject := repo + "/.github/workflows/release.yml@refs/tags/" + tag
		return sigverify.VerifyBundle(bundle, artifact, sigverify.Trust{Material: root, Identity: sigverify.Identity{
			Issuer:        sigverify.ReleaseIdentity.Issuer,
			SubjectRegexp: "^" + regexp.QuoteMeta(subject) + "$",
		}})
	}
	return upgrade.VerifierFunc(func(ctx context.Context, bundle, artifact []byte) error {
		return untilDone(ctx, func() error { return verify(bundle, artifact) })
	})
}

// again calls f up to n times until it succeeds, with a wait in between. On
// Windows two first runs at once can be in each other's way in the cache of
// Sigstore's keys.
func again[T any](n int, wait time.Duration, f func() (T, error)) (T, error) {
	for {
		v, err := f()
		if n--; err == nil || n <= 0 {
			return v, err
		}
		time.Sleep(wait)
	}
}

// untilDone runs f, or gives up on it when ctx ends: fetching Sigstore's keys
// takes no context, and Ctrl-C must work meanwhile.
func untilDone(ctx context.Context, f func() error) error {
	done := make(chan error, 1)
	go func() { done <- f() }()
	select {
	case err := <-done:
		return err
	case <-ctx.Done():
		return ctx.Err()
	}
}

// ErrCancelled is what Install returns after Ctrl-C or SIGTERM.
var ErrCancelled = errors.New("cancelled; the next run finishes the installation")

// errReplaced says that something else took this program's place meanwhile.
var errReplaced = errors.New("another program was installed here meanwhile")

// Self is the path of the running program, with symlinks followed.
func Self() (string, error) {
	exe, err := os.Executable()
	if err != nil {
		return "", err
	}
	return filepath.EvalSymlinks(exe)
}

// Install downloads the release, checks it as `ytrack upgrade` does and puts it
// in place of exe. After any failure exe is as it was, so the next run tries
// again. When another run or an upgrade replaced exe meanwhile, that one stays.
func (i *Installer) Install(exe string) error {
	if !update.IsRelease(i.Version) {
		return fmt.Errorf("this is a development build (%s) of the program `go install` runs; build ytrack itself with cargo, see %s/blob/main/CONTRIBUTING.md", i.Version, repo)
	}
	if !slices.Contains(platforms, i.Platform) {
		return fmt.Errorf("there is no ytrack release for %s; build it with cargo, see %s/blob/main/CONTRIBUTING.md", i.Platform, repo)
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	ctx, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	fmt.Fprintf(i.Log, "Finishing the installation of ytrack %s...\n", i.Version)
	err := i.replace(ctx, exe)
	if errors.Is(err, errReplaced) {
		return nil
	}
	if err != nil {
		if errors.Is(context.Cause(ctx), context.Canceled) {
			return ErrCancelled
		}
		return fmt.Errorf("could not finish the installation: %w\nThe next run tries again; %s/releases has the download too", err, repo)
	}
	return nil
}

func (i *Installer) replace(ctx context.Context, exe string) error {
	before, err := os.Stat(exe)
	if err != nil {
		return err
	}
	tag := "v" + i.Version
	rel, err := i.Releases.Tag(ctx, tag)
	if errors.Is(err, update.ErrReleaseNotFound) {
		return fmt.Errorf("release %s not found; a version just published takes some minutes to appear", tag)
	}
	if err != nil {
		return err
	}
	if rel.Tag != tag {
		return fmt.Errorf("asked for release %s and got %s", tag, rel.Tag)
	}
	goos, goarch, _ := strings.Cut(i.Platform, "/")
	d := &upgrade.Downloader{
		HTTP: i.Releases.HTTP, APIURL: i.Releases.APIURL, UserAgent: i.Releases.UserAgent, Token: i.Releases.Token,
		GOOS: goos, GOARCH: goarch, Verifier: i.Verifier,
	}
	bin, err := d.Binary(ctx, rel)
	if err != nil {
		return err
	}
	return upgrade.ReplaceExecutable(exe, bin, func(candidate string) error {
		if err := upgrade.SmokeTest(ctx, upgrade.RunBinary, candidate, i.Version); err != nil {
			return err
		}
		if now, err := os.Stat(exe); err != nil || !os.SameFile(before, now) || now.Size() != before.Size() || !now.ModTime().Equal(before.ModTime()) {
			return errReplaced
		}
		return nil
	})
}
