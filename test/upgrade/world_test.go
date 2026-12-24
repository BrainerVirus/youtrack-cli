// Package upgrade runs real ytrack binaries, Go and Rust, against a fake
// GitHub that serves signed releases, and checks what `ytrack upgrade` does to
// the installed file, the state directory and the terminal.
//
// The binaries are unmodified in how they reach GitHub: HTTPS_PROXY leads them
// to the fake and SSL_CERT_FILE makes them trust it. Only their signature
// check trusts the suite's own Sigstore (see verifytest).
package upgrade

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"maps"
	"math/big"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/sigstore/sigstore-go/pkg/root"

	"github.com/BrainerVirus/youtrack-cli/internal/update"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade"
	"github.com/BrainerVirus/youtrack-cli/internal/upgrade/upgradetest"
)

const (
	oldVersion = "0.10.1"
	newVersion = "0.11.0"
	devVersion = "0.10.1-3-gabc1234"
)

// binaries are the builds under test. The Rust builds named like a Go one have
// its version, so both must print the same.
type binaries struct {
	goOld, goDev              string
	rustOld, rustDev, rustNew string
	rustRelease               string // rustOld with a release's verifier, at tufTaken
	wired                     bool   // main.rs runs the release check around commands
}

var build = sync.OnceValues(buildAll)

// exeSuffix ends the name of a program.
var exeSuffix = map[bool]string{true: ".exe"}[runtime.GOOS == "windows"]

// devBuilds: the only test with development builds needsShell.
const devBuilds = runtime.GOOS != "windows"

// needsShell skips a test whose fake releases are shell scripts or that sends
// signals.
func needsShell(t *testing.T) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("Windows runs no shell scripts")
	}
}

// built returns the binaries, or skips without cargo.
func built(t *testing.T) *binaries {
	t.Helper()
	if testing.Short() {
		t.Skip("builds seven binaries")
	}
	if os.Getenv("UPGRADE_SUITE") == "elsewhere" {
		t.Skip("CI's upgrade job runs this")
	}
	if _, err := exec.LookPath("cargo"); err != nil {
		t.Skip("cargo is not installed")
	}
	b, err := build()
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func buildAll() (*binaries, error) {
	repo, err := filepath.Abs("../..")
	if err != nil {
		return nil, err
	}
	// A fixed place, so cargo rebuilds only what changed.
	dir := filepath.Join(repo, "rust", "target", "upgrade-suite")
	if err := os.MkdirAll(dir, 0o750); err != nil {
		return nil, err
	}
	in := func(name string) string { return filepath.Join(dir, name+exeSuffix) }
	run := func(env []string, name string, args ...string) error {
		cmd := exec.Command(name, args...)
		cmd.Dir, cmd.Env = repo, append(os.Environ(), env...)
		if out, err := cmd.CombinedOutput(); err != nil {
			return fmt.Errorf("%s %s: %w\n%s", name, strings.Join(args, " "), err, out)
		}
		return nil
	}
	b, verifier := &binaries{}, in("verifytest")
	if err := run([]string{"CGO_ENABLED=0"}, "go", "build", "-o", verifier, "./test/upgrade/verifytest"); err != nil {
		return nil, err
	}
	overlay, err := overlayVerifier(repo, dir, verifier)
	if err != nil {
		return nil, err
	}
	const pkg = "github.com/BrainerVirus/youtrack-cli/internal/build.Version="
	b.goOld, b.goDev = in("go-old"), in("go-dev")
	golang := make(chan error, 1) // Beside cargo, which takes longer.
	go func() {
		var err error
		for _, g := range [][2]string{{b.goOld, oldVersion}, {b.goDev, devVersion}} {
			if g[0] == b.goDev && !devBuilds {
				continue
			}
			if err == nil {
				err = run([]string{"CGO_ENABLED=0"}, "go", "build", "-ldflags", "-X "+pkg+g[1], "-o", g[0], "-tags", "verifierblob", "-overlay", overlay, "./cmd/ytrack-go")
			}
			if err == nil {
				err = os.Chmod(g[0], 0o755) // As installed, whatever the umask.
			}
		}
		golang <- err
	}()
	for _, r := range []struct {
		out     *string
		name    string
		version string
	}{
		{&b.rustOld, "rust-old", oldVersion},
		{&b.rustNew, "rust-new", newVersion},
		{&b.rustDev, "rust-dev", devVersion},
		{&b.rustRelease, "rust-release", oldVersion},
	} {
		if r.name == "rust-dev" && !devBuilds {
			continue
		}
		*r.out = in(r.name)
		args := []string{"rustc", "--manifest-path", "rust/Cargo.toml", "--bin", "ytrack", "--", "-Cstrip=symbols"}
		if r.name == "rust-release" {
			args = append(args, "--cfg", "ytrack_test_clock")
		} else {
			args = append(args, "--cfg", "ytrack_test_verifier")
		}
		if err := run([]string{"YTRACK_VERSION=" + r.version, "YTRACK_TEST_VERIFIER=" + verifier, "YTRACK_TEST_CLOCK=" + tufTaken}, "cargo", args...); err != nil {
			return nil, err
		}
		target := os.Getenv("CARGO_TARGET_DIR")
		if target == "" {
			target = filepath.Join(repo, "rust", "target")
		}
		if err := copyFile(filepath.Join(target, "debug", "ytrack"+exeSuffix), *r.out); err != nil {
			return nil, err
		}
	}
	if err := <-golang; err != nil {
		return nil, err
	}
	src, err := os.ReadFile(filepath.Join(repo, "rust", "src", "main.rs"))
	b.wired = bytes.Contains(src, []byte("notice::start"))
	return b, err
}

// overlayVerifier makes the Go build embed verifier where a release embeds
// ytrack-verify, without writing into the source tree.
func overlayVerifier(repo, dir, verifier string) (string, error) {
	data, err := os.ReadFile(verifier)
	if err != nil {
		return "", err
	}
	var gz bytes.Buffer
	zw := gzip.NewWriter(&gz)
	if _, err := zw.Write(data); err != nil {
		return "", err
	}
	if err := zw.Close(); err != nil {
		return "", err
	}
	blob := filepath.Join(dir, "verifier.gz")
	if err := os.WriteFile(blob, gz.Bytes(), 0o600); err != nil {
		return "", err
	}
	embedded := filepath.Join(repo, "internal", "upgrade", "verifierblob",
		"ytrack-verify_"+runtime.GOOS+"_"+runtime.GOARCH+".gz")
	b, err := json.Marshal(map[string]map[string]string{"Replace": {embedded: blob}})
	if err != nil {
		return "", err
	}
	overlay := filepath.Join(dir, "overlay.json")
	return overlay, os.WriteFile(overlay, b, 0o600)
}

func copyFile(from, to string) error {
	data, err := os.ReadFile(from)
	if err != nil {
		return err
	}
	// A new file: the old one may still be running.
	if err := os.Remove(to); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return os.WriteFile(to, data, 0o755)
}

// github is a fake api.github.com and github.com behind an HTTPS proxy.
type github struct {
	*upgradetest.Server
	proxy    *httptest.Server
	ca       string // PEM file
	root     string // the Sigstore's trusted root
	mu       sync.Mutex
	requests []string
	tunnels  map[string]bool // what the proxy was asked for, and with which login
	refuse   int             // the proxy's answer, when not 200
}

// tufHost serves Sigstore's keys: a copy made at tufTaken, which expires a few
// days later. rust-release checks it at that time, so the test does not depend on
// today's date.
const (
	tufHost  = "tuf-repo-cdn.sigstore.dev"
	tufTaken = "2026-12-24T04:00:00Z"
)

func newGitHub(t *testing.T, releases ...*upgradetest.Release) *github {
	t.Helper()
	s := upgradetest.NewSigstore(t)
	g := &github{Server: upgradetest.NewServer(t, s, releases...), tunnels: map[string]bool{}}
	g.URL = "https://github.com" // where its releases say their files are

	logs := s.VS.RekorLogs()
	for id, log := range logs {
		// The virtual log's ID is its hex form; a trusted root holds the bytes.
		raw, err := hex.DecodeString(id)
		if err != nil {
			t.Fatal(err)
		}
		log.ID = raw
	}
	trusted, err := root.NewTrustedRoot(root.TrustedRootMediaType01, s.VS.FulcioCertificateAuthorities(),
		nil, s.VS.TimestampingAuthorities(), logs)
	if err != nil {
		t.Fatal(err)
	}
	b, err := trusted.MarshalJSON()
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	g.root, g.ca = filepath.Join(dir, "trusted_root.json"), filepath.Join(dir, "ca.pem")
	if err := os.WriteFile(g.root, b, 0o600); err != nil {
		t.Fatal(err)
	}

	front := httptest.NewUnstartedServer(http.HandlerFunc(g.serve))
	front.TLS = &tls.Config{Certificates: []tls.Certificate{certificate(t, g.ca, "api.github.com", "github.com", tufHost)}}
	front.StartTLS()
	t.Cleanup(front.Close)
	g.proxy = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodConnect {
			g.record("PLAIN " + r.URL.String())
			http.Error(w, "only CONNECT", http.StatusBadGateway)
			return
		}
		g.mu.Lock()
		g.tunnels[strings.TrimSpace(r.Host+" "+r.Header.Get("Proxy-Authorization"))] = true
		refuse := g.refuse
		g.mu.Unlock()
		if refuse != 0 {
			w.WriteHeader(refuse)
			return
		}
		tunnel(w, front.Listener.Addr().String())
	}))
	t.Cleanup(g.proxy.Close)
	return g
}

// reset forgets the requests so far; from here on the proxy answers refuse, when
// it is not 0, instead of opening a tunnel.
func (g *github) reset(refuse int) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.requests, g.tunnels, g.refuse = nil, map[string]bool{}, refuse
}

func (g *github) record(line string) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.requests = append(g.requests, line)
}

// log lists the requests, then the tunnels asked of the proxy. A tunnel counts
// once: how long a connection is reused is each client's own choice.
func (g *github) log() string {
	g.mu.Lock()
	defer g.mu.Unlock()
	lines := slices.Clone(g.requests)
	for _, t := range slices.Sorted(maps.Keys(g.tunnels)) {
		lines = append(lines, "CONNECT "+t)
	}
	return strings.Join(lines, "\n")
}

func (g *github) serve(w http.ResponseWriter, r *http.Request) {
	g.record(strings.TrimSpace(fmt.Sprintf("%s %s%s %s %s", r.Method, r.Host, r.URL.Path, r.Header.Get("Accept"), r.Header.Get("Authorization"))))
	if r.Host == tufHost {
		http.FileServer(http.Dir("testdata/tuf")).ServeHTTP(w, r)
		return
	}
	g.Config.Handler.ServeHTTP(w, r)
}

func tunnel(w http.ResponseWriter, to string) {
	up, err := net.Dial("tcp", to)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}
	down, early, err := w.(http.Hijacker).Hijack()
	if err != nil {
		_ = up.Close()
		return
	}
	pipe := func(to io.Writer, from io.Reader) {
		_, _ = io.Copy(to, from)
		_ = up.Close()
		_ = down.Close()
	}
	_, _ = io.WriteString(down, "HTTP/1.1 200 OK\r\n\r\n")
	go pipe(up, early) // early also holds what the client sent before the hijack
	go pipe(down, up)
}

// certificate returns a server certificate for hosts, signed by a new CA that
// is written to caFile.
func certificate(t *testing.T, caFile string, hosts ...string) tls.Certificate {
	t.Helper()
	fatal := func(err error) {
		if err != nil {
			t.Fatal(err)
		}
	}
	caKey, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	fatal(err)
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	fatal(err)
	from, to := time.Now().Add(-time.Hour), time.Now().Add(24*time.Hour)
	ca := &x509.Certificate{
		SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "ytrack test CA"}, NotBefore: from, NotAfter: to,
		IsCA: true, BasicConstraintsValid: true, KeyUsage: x509.KeyUsageCertSign,
	}
	leaf := &x509.Certificate{
		SerialNumber: big.NewInt(2), Subject: pkix.Name{CommonName: hosts[0]}, NotBefore: from, NotAfter: to,
		DNSNames: hosts, KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	caDER, err := x509.CreateCertificate(rand.Reader, ca, ca, &caKey.PublicKey, caKey)
	fatal(err)
	der, err := x509.CreateCertificate(rand.Reader, leaf, ca, &key.PublicKey, caKey)
	fatal(err)
	fatal(os.WriteFile(caFile, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: caDER}), 0o600))
	return tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key}
}

// world is one installed ytrack with its own home, state and temp directories.
type world struct {
	t        *testing.T
	dir, exe string
	gh       *github
	env      []string
}

// install puts a copy of bin at exe under a new directory.
func install(t *testing.T, bin, exe string, gh *github) *world {
	t.Helper()
	// The real path: ytrack names itself by it, and macOS and Windows have
	// links or short names in the way.
	dir, err := filepath.EvalSymlinks(worldDir(t))
	if err != nil {
		t.Fatal(err)
	}
	w := &world{t: t, dir: dir, gh: gh}
	w.exe = filepath.Join(w.dir, filepath.FromSlash(exe)+exeSuffix)
	for _, d := range []string{filepath.Dir(w.exe), w.path("tmp"), w.path("home"), w.path("nothing")} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	// A link where there can be one: a file this process just wrote cannot be
	// run while another test starts a program ("text file busy"). An upgrade
	// puts a new file in its place, so the build stays as it is.
	err = os.Link(bin, w.exe)
	if err != nil && runtime.GOOS != "windows" {
		err = exec.CommandContext(t.Context(), "cp", bin, w.exe).Run() // Another file system.
	} else if err != nil {
		err = copyFile(bin, w.exe)
	}
	if err != nil {
		t.Fatal(err)
	}
	return w
}

// worldDir is t.TempDir, but waits for what the last command left running: a
// release check in the background may still write its state.
func worldDir(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "ytrack-upgrade-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		var err error
		for range 100 {
			if err = os.RemoveAll(dir); err == nil {
				return
			}
			time.Sleep(100 * time.Millisecond)
		}
		t.Errorf("cannot remove %s: %v", dir, err)
	})
	return dir
}

func (w *world) path(name string) string  { return filepath.Join(w.dir, name) }
func (w *world) state(name string) string { return filepath.Join(w.dir, "state", "ytrack", name) }

func (w *world) config(yaml string) {
	w.t.Helper()
	if err := os.MkdirAll(w.path("config"), 0o700); err != nil {
		w.t.Fatal(err)
	}
	if err := os.WriteFile(w.path("config/config.yml"), []byte(yaml), 0o600); err != nil {
		w.t.Fatal(err)
	}
}

// readOnly makes a directory refuse new files until the test ends.
func (w *world) readOnly(dir string) {
	w.t.Helper()
	if runtime.GOOS == "windows" || os.Getuid() == 0 {
		w.t.Skip("a read-only directory does not stop this user")
	}
	if err := os.Chmod(dir, 0o500); err != nil {
		w.t.Fatal(err)
	}
	w.t.Cleanup(func() { _ = os.Chmod(dir, 0o700) })
}

func (w *world) command(args ...string) *exec.Cmd {
	ctx, cancel := context.WithTimeout(w.t.Context(), time.Minute)
	w.t.Cleanup(cancel)
	cmd := exec.CommandContext(ctx, w.exe, args...)
	cmd.Dir = w.dir
	// PATH leads nowhere, so the developer's gh is never asked for its token.
	cmd.Env = append([]string{
		"HOME=" + w.path("home"), "PATH=" + w.path("nothing"), "TMPDIR=" + w.path("tmp"), "TZ=America/Santiago",
		"XDG_STATE_HOME=" + w.path("state"), "YTRACK_CONFIG_DIR=" + w.path("config"),
		"HTTPS_PROXY=" + w.gh.proxy.URL, "HTTP_PROXY=" + w.gh.proxy.URL,
		"SSL_CERT_FILE=" + w.gh.ca, "YTRACK_TEST_TRUSTED_ROOT=" + w.gh.root,
	}, w.env...)
	if runtime.GOOS == "windows" {
		cmd.Env = append(cmd.Env, "SYSTEMROOT="+os.Getenv("SYSTEMROOT"), "TEMP="+w.path("tmp"), "TMP="+w.path("tmp"),
			"USERPROFILE="+w.path("home"), "APPDATA="+w.path("home"), "LOCALAPPDATA="+w.path("home"))
	}
	return cmd
}

type result struct {
	stdout, stderr string
	code           int
}

func (w *world) run(args ...string) result {
	w.t.Helper()
	cmd := w.command(args...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		w.t.Fatal(err)
	}
	return result{w.clean(stdout.String()), w.clean(stderr.String()), cmd.ProcessState.ExitCode()}
}

var (
	candidate = regexp.MustCompile(`\.ytrack\.new-[^: ]+`)
	instant   = regexp.MustCompile(`\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?-0[34]:00`)
)

// clean removes what differs between any two runs: the directory, the
// candidate's random name and the current time.
func (w *world) clean(s string) string {
	s = strings.ReplaceAll(s, w.dir, "$DIR")
	if runtime.GOOS == "windows" {
		s = strings.ReplaceAll(strings.ReplaceAll(s, `\`, "/"), ".exe", "")
	}
	return instant.ReplaceAllString(candidate.ReplaceAllString(s, ".ytrack.new-X"), "NOW")
}

func (w *world) installed() []byte {
	w.t.Helper()
	b, err := os.ReadFile(w.exe)
	if err != nil {
		w.t.Fatal(err)
	}
	return b
}

func (w *world) writeState(s update.State) {
	w.t.Helper()
	if err := update.WriteState(w.state(update.StateFile), s); err != nil {
		w.t.Fatal(err)
	}
}

// leftovers lists files an upgrade should have removed.
func (w *world) leftovers() []string {
	var left []string
	for _, dir := range []string{filepath.Dir(w.exe), w.path("tmp")} {
		entries, _ := os.ReadDir(dir)
		for _, e := range entries {
			// Windows keeps the binary that was running until the next upgrade.
			if p := filepath.Join(dir, e.Name()); p != w.exe && p != w.exe+upgrade.OldSuffix {
				left = append(left, p)
			}
		}
	}
	if upgrade.LockHeld(w.state(upgrade.LockFile)) {
		left = append(left, upgrade.LockFile)
	}
	return left
}

func read(t *testing.T, path string) []byte {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

// release is version with bin as this platform's binary.
func release(t *testing.T, version, bin string) *upgradetest.Release {
	t.Helper()
	data := read(t, bin)
	return &upgradetest.Release{Version: version, Binary: func(platform string) []byte {
		if platform == runtime.GOOS+"/"+runtime.GOARCH {
			return data
		}
		return []byte("ytrack for " + platform)
	}}
}

// scripted is version with a shell script as its binary.
func scripted(version, script string) *upgradetest.Release {
	return &upgradetest.Release{Version: version, Binary: func(string) []byte { return []byte("#!/bin/sh\n" + script + "\n") }}
}
