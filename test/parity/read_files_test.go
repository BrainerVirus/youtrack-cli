package parity

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/BrainerVirus/youtrack-cli/internal/cmdtest"
)

// TestParityReadDownloads saves attachments from the sample server.
func TestParityReadDownloads(t *testing.T) {
	t.Parallel()
	add := func(names ...string) func(*cmdtest.FakeYouTrack) {
		return func(yt *cmdtest.FakeYouTrack) {
			for i, n := range names {
				yt.AddAttachment("NSR-40", n, fmt.Sprintf("content %d", i))
			}
		}
	}
	missing := func(yt *cmdtest.FakeYouTrack) { yt.MissingFiles = []string{"8-1"} }
	mine := map[string]string{"trace.log": "mine"}
	get := func(name string, setup func(*cmdtest.FakeYouTrack), files map[string]string, args ...string) readFlow {
		return readFlow{name: name, setup: setup, files: files, args: append([]string{"issue", "download", "NSR-40"}, args...)}
	}
	compareFlows(t, []readFlow{
		get("into this folder", nil, nil),
		get("into a new folder", nil, nil, "-o", "a/b/../c/"),
		get("into a folder below a file", nil, map[string]string{"f": "x"}, "-o", "f/x/y"),
		get("into a file", nil, map[string]string{"f": "x"}, "-o", "f"),
		get("into a folder it may not write", nil, nil, "-o", "/proc/self"),
		get("a file that exists", nil, mine),
		get("a file that exists, in a folder", nil, map[string]string{"out/trace.log": "mine"}, "-o", "./out"),
		get("--clobber", nil, mine, "--clobber"),
		get("--clobber keeps the old file when it fails", missing, mine, "--clobber"),
		get("one fails", missing, nil),
		get("by name and ID", nil, nil, "8-2", "trace.log"),
		get("of a comment", nil, nil, "--comment", "4-2"),
		get("unsafe names", add("../evil.txt", "NUL.txt", "a. ", "..", `C:\x`, "tab\there", "q\"<|>?*", "com¹", "\x1b[31mred", ""), nil),
		get("unsafe names by name", add("../evil.txt"), nil, "../evil.txt", "-o", "out"),
		get("names used twice", add("trace.log", "TRACE.LOG", "trace-8-502.log", ".rc", ".rc", "a.b.c", "a.b.c", "x", "x"), nil),
		{name: "a wrong token", args: []string{"issue", "download", "NSR-40"}, env: []string{"YTRACK_TOKEN=wrong"}},
	})
}

// fileServer lists one attachment of APP-1 with the address that ref makes,
// and serves files in many ways. It records every request.
func fileServer(t *testing.T, rec *recorder, elsewhere string, ref func(url string) string) *httptest.Server {
	t.Helper()
	mux := http.NewServeMux()
	srv := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec.add(fmt.Sprintf("%s %s auth=%q accept=%q encoding=%q", r.Method, r.RequestURI, r.Header.Get("Authorization"), r.Header.Get("Accept"), r.Header.Get("Accept-Encoding")))
		mux.ServeHTTP(w, r)
	}))
	handle := func(path string, h http.HandlerFunc) { mux.HandleFunc("/yt/"+path, h) }
	handle("api/issues/APP-1/attachments", func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("$skip") != "0" {
			_, _ = io.WriteString(w, "[]")
			return
		}
		_, _ = fmt.Fprintf(w, `[{"id":"8-1","name":"f.bin","size":3,"url":%q}]`, ref(srv.URL))
	})
	handle("ok", func(w http.ResponseWriter, _ *http.Request) { _, _ = io.WriteString(w, "file bytes") })
	handle("empty", func(http.ResponseWriter, *http.Request) {})
	handle("chunked", func(w http.ResponseWriter, _ *http.Request) {
		for range 3 {
			_, _ = io.WriteString(w, "part ")
			w.(http.Flusher).Flush()
		}
	})
	handle("zipped", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Encoding", "gzip")
		z := gzip.NewWriter(w)
		_, _ = io.WriteString(z, strings.Repeat("unzipped ", 1000))
		_ = z.Close()
	})
	handle("fail/{code}", func(w http.ResponseWriter, r *http.Request) {
		var code int
		_, _ = fmt.Sscan(r.PathValue("code"), &code)
		w.WriteHeader(code)
		_, _ = io.WriteString(w, `{"error":"Oops","error_description":"no file"}`)
	})
	redirect := func(to string) http.HandlerFunc {
		return func(w http.ResponseWriter, r *http.Request) { http.Redirect(w, r, to, http.StatusFound) }
	}
	handle("moved", redirect("/yt/ok?again=1"))
	handle("outside", redirect("/other/ok"))
	handle("away", redirect(elsewhere+"/steal"))
	partial := func(w http.ResponseWriter) {
		w.Header().Set("Content-Length", "100")
		_, _ = io.WriteString(w, "part")
		w.(http.Flusher).Flush()
	}
	handle("cut", func(w http.ResponseWriter, _ *http.Request) { partial(w) })
	handle("stall", func(w http.ResponseWriter, r *http.Request) { partial(w); <-r.Context().Done() })
	handle("silent", func(_ http.ResponseWriter, r *http.Request) { <-r.Context().Done() })
	// Longer in all than the timeout, but never silent for that long.
	handle("slow", func(w http.ResponseWriter, _ *http.Request) {
		for range 6 {
			_, _ = io.WriteString(w, "x")
			w.(http.Flusher).Flush()
			time.Sleep(300 * time.Millisecond)
		}
	})
	srv.Start()
	t.Cleanup(srv.Close)
	return srv
}

// TestParityReadFileAddresses downloads from every kind of address and answer.
// The token must stay below the service URL.
func TestParityReadFileAddresses(t *testing.T) {
	t.Parallel()
	b := builds(t)
	at := func(path string) func(string) string { return func(string) string { return path } }
	under := func(old, now string) func(string) string {
		return func(url string) string { return strings.Replace(url, old, now, 1) + "/yt/ok?sign=1" }
	}
	for _, c := range []struct {
		name string
		ref  func(url string) string
		want string
	}{
		{"a path", at("/yt/ok?sign=a%20b&updated=1"), ""},
		{"a path outside the service", at("/ok"), "HTTP 404"},
		{"a relative path", at("yt/ok"), ""},
		{"the service's origin", func(url string) string { return url + "/yt/ok" }, ""},
		{"another case", under("http://", "HTTP://"), ""},
		{"another host", under("127.0.0.1", "localhost"), "refusing to download from"},
		{"another scheme", under("http://", "https://"), "refusing to download from"},
		{"another port", at("http://127.0.0.1:1/yt/ok?sign=secret"), "refusing to download from"},
		{"a host without a scheme", at("//evil.example/yt/ok"), "refusing to download from"},
		{"credentials", under("http://", "http://mallory:hunter2@"), "the URL holds credentials"},
		{"a user", under("http://", "http://mallory@"), "the URL holds credentials"},
		{"a file", at("file:///etc/passwd"), "not http(s)"},
		{"no address", at(""), "gave no download URL"},
		{"a bad escape", at("/yt/%zz"), "invalid file URL"},
		{"an empty file", at("/yt/empty"), ""},
		{"a chunked file", at("/yt/chunked"), ""},
		{"a zipped answer", at("/yt/zipped"), ""},
		{"a redirect", at("/yt/moved"), ""},
		{"a redirect outside the service", at("/yt/outside"), "refusing redirect"},
		{"a redirect to another host", at("/yt/away"), "refusing redirect"},
		{"a 401", at("/yt/fail/401"), "HTTP 401"},
		{"a 503 is not tried again", at("/yt/fail/503"), "HTTP 503"},
		{"cut short", at("/yt/cut"), "unexpected EOF"},
		{"stalled", at("/yt/stall?sign=secret"), "request timed out after 700ms"},
		{"no answer", at("/yt/silent?sign=secret"), "request timed out after 700ms"},
		{"slow", at("/yt/slow"), ""},
	} {
		for _, clobber := range []bool{false, true} {
			t.Run(fmt.Sprintf("%s, clobber %v", c.name, clobber), func(t *testing.T) {
				t.Parallel()
				rec := &recorder{}
				other := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { rec.add("ELSEWHERE") }))
				defer other.Close()
				srv := fileServer(t, rec, other.URL, c.ref)
				f := readFlow{args: []string{"issue", "download", "APP-1"}, env: []string{"YTRACK_TIMEOUT=700ms"}, want: c.want}
				if clobber {
					f.args, f.files = append(f.args, "--clobber"), map[string]string{"f.bin": "old"}
				}
				run := func(bin string) outcome {
					rec.take()
					o := runFlow(t, bin, srv.URL+"/yt", f)
					o.stdout, o.stderr = strings.ReplaceAll(o.stdout, other.URL, "OTHER"), strings.ReplaceAll(o.stderr, other.URL, "OTHER")
					o.stderr = strings.ReplaceAll(o.stderr, srv.URL, "SERVER")
					o.requests = rec.take()
					for _, r := range o.requests {
						if strings.Contains(r, fakeToken) && !strings.HasPrefix(r, "GET /yt/") {
							t.Errorf("%s sent the token outside the service: %s", filepath.Base(bin), r)
						}
					}
					return o
				}
				want := run(b.golang)
				compare(t, run(b.rust), want)
			})
		}
	}
}

// TestParityReadInterrupted stops a download in the middle of a file.
func TestParityReadInterrupted(t *testing.T) {
	b := builds(t)
	if runtime.GOOS == "windows" {
		t.Skip("no signals to send on Windows")
	}
	for _, sig := range []os.Signal{os.Interrupt, syscall.SIGTERM} {
		for _, args := range [][]string{nil, {"--clobber"}} {
			t.Run(fmt.Sprint(sig, args), func(t *testing.T) {
				t.Parallel()
				run := func(bin string) outcome {
					started := make(chan struct{}, 1)
					srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
						switch {
						case strings.HasSuffix(r.URL.Path, "/attachments") && r.URL.Query().Get("$skip") == "0":
							_, _ = io.WriteString(w, `[{"id":"8-1","name":"a.txt","url":"/a"},{"id":"8-2","name":"b\tc.txt","url":"/b"},{"id":"8-3","name":"d.txt","url":"/a"}]`)
						case strings.HasSuffix(r.URL.Path, "/attachments"):
							_, _ = io.WriteString(w, "[]")
						case r.URL.Path == "/a":
							_, _ = io.WriteString(w, "whole")
						default:
							_, _ = io.WriteString(w, "partial")
							w.(http.Flusher).Flush()
							started <- struct{}{}
							<-r.Context().Done()
						}
					}))
					defer srv.Close()
					dir := t.TempDir()
					work := filepath.Join(dir, "work")
					if err := os.Mkdir(work, 0o700); err != nil {
						t.Fatal(err)
					}
					ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
					defer cancel()
					cmd := exec.CommandContext(ctx, bin, append([]string{"issue", "download", "APP-1"}, args...)...)
					cmd.Dir = work
					cmd.Env = []string{"HOME=" + dir, "PATH=" + os.Getenv("PATH"), "YTRACK_HOST=" + srv.URL, "YTRACK_TOKEN=" + fakeToken, "YTRACK_NO_UPDATE_NOTIFIER=1"}
					var stdout, stderr bytes.Buffer
					cmd.Stdout, cmd.Stderr = &stdout, &stderr
					if err := cmd.Start(); err != nil {
						t.Fatal(err)
					}
					select {
					case <-started:
					case <-ctx.Done():
						t.Fatal("the download did not start")
					}
					// The file exists by now, with or without its first bytes.
					if err := cmd.Process.Signal(sig); err != nil {
						t.Fatal(err)
					}
					_ = cmd.Wait()
					return outcome{stdout: stdout.String(), stderr: stderr.String() + filesLeft(t, work, ""), code: cmd.ProcessState.ExitCode()}
				}
				want := run(b.golang)
				if want.code != 2 || !strings.Contains(want.stderr, "interrupted") {
					t.Fatalf("Go: exit %d\n%s", want.code, want.stderr)
				}
				got := run(b.rust)
				got.stderr, want.stderr = noDirs(got.stderr), noDirs(want.stderr)
				compare(t, got, want)
			})
		}
	}
}

// noDirs drops the folder from the lines of filesLeft.
func noDirs(s string) string {
	lines := strings.Split(s, "\n")
	for i, l := range lines {
		if strings.HasPrefix(l, "== ") {
			lines[i] = "== " + filepath.Base(l)
		}
	}
	return strings.Join(lines, "\n")
}

// TestParityReadRefusedUpload has a server answer before it read the file and
// close the connection. Both builds must show that answer, not the write that
// failed.
func TestParityReadRefusedUpload(t *testing.T) {
	t.Parallel()
	b := builds(t)
	refuse := http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusRequestEntityTooLarge)
		_, _ = io.WriteString(w, `{"error":"too_large","error_description":"The file is too large"}`)
	})
	dir := t.TempDir()
	file, roots := filepath.Join(dir, "big.log"), filepath.Join(dir, "roots.pem")
	if err := os.WriteFile(file, make([]byte, 64<<20), 0o600); err != nil {
		t.Fatal(err)
	}
	for scheme, serve := range map[string]func(http.Handler) *httptest.Server{"http": httptest.NewServer, "https": httptest.NewTLSServer} {
		t.Run(scheme, func(t *testing.T) {
			srv := serve(refuse)
			defer srv.Close()
			f := readFlow{args: []string{"issue", "attach", "APP-1", file}, want: "HTTP 413: The file is too large (too_large)"}
			if c := srv.Certificate(); c != nil {
				if err := os.WriteFile(roots, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: c.Raw}), 0o600); err != nil {
					t.Fatal(err)
				}
				f.env = []string{"SSL_CERT_FILE=" + roots}
			}
			got, want := runFlow(t, b.rust, srv.URL, f), runFlow(t, b.golang, srv.URL, f)
			if want.code != 1 {
				t.Errorf("the Go build exits %d", want.code)
			}
			compare(t, got, want)
		})
	}
}

// hostFlow is a command on a machine with two logged-in hosts, of which only
// B has the project NSR.
type hostFlow struct {
	name string
	args []string
	env  []string
	// dir is the working directory below the home directory.
	dir string
	// pathsA and pathsB are the folders tied to each host.
	pathsA, pathsB string
}

// TestParityReadHosts names issues by ID and URL on two hosts and compares
// which one is asked and what is said about it.
func TestParityReadHosts(t *testing.T) {
	t.Parallel()
	b := builds(t)
	if runtime.GOOS == "windows" {
		t.Skip("the folder rules here are for a POSIX home directory")
	}
	flows := []hostFlow{
		{name: "by project", args: []string{"view", "NSR-40", "--json", "idReadable,url"}},
		{name: "by project with a folder rule", args: []string{"view", "NSR-40", "--json", "idReadable"}, dir: "work", pathsA: "~/work/**"},
		{name: "a folder rule for the owner", args: []string{"view", "NSR-40", "--json", "idReadable"}, dir: "work", pathsB: "~/work/**"},
		{name: "a fenced owner", args: []string{"view", "NSR-40"}, pathsB: "~/work/**"},
		{name: "--host", args: []string{"view", "NSR-40", "--host", "{A}"}},
		{name: "YTRACK_HOST", args: []string{"view", "NSR-40"}, env: []string{"YTRACK_HOST={A}"}},
		{name: "a project on no host", args: []string{"view", "ZZZ-1"}},
		{name: "a missing issue of the owner", args: []string{"view", "NSR-99"}},
		{name: "a database ID", args: []string{"view", "2-4040"}},
		{name: "a URL", args: []string{"view", "http://{B}/issue/NSR-40/slug?x=1#y", "--json", "idReadable,url"}},
		{name: "a URL without a scheme", args: []string{"view", "{B}/projects/NSR/issues/NSR-40", "--json", "idReadable"}},
		{name: "a URL of the wrong host", args: []string{"view", "http://{A}/issue/NSR-40"}},
		{name: "a URL and another --host", args: []string{"view", "http://{B}/issue/NSR-40", "--host", "{A}"}},
		{name: "a URL and another YTRACK_HOST", args: []string{"view", "http://{B}/issue/NSR-40"}, env: []string{"YTRACK_HOST={A}"}},
		{name: "a URL and its --host", args: []string{"view", "http://{B}/issue/NSR-40", "--host", "{B}", "--json", "id"}},
		{name: "a URL on a fenced host", args: []string{"view", "http://{B}/issue/NSR-40"}, pathsB: "~/work/**"},
		{name: "a URL on a fenced host in its folder", args: []string{"view", "http://{B}/issue/NSR-40", "--json", "id"}, dir: "work", pathsB: "~/work/**"},
		{name: "a URL on an unknown host", args: []string{"view", "https://x.example/issue/NSR-40"}},
		{name: "a URL on an unknown host and a token", args: []string{"view", "https://x.example/issue/NSR-40"}, env: []string{"YTRACK_TOKEN={TOKEN}"}},
		{name: "a token and no other host", args: []string{"view", "NSR-40"}, env: []string{"YTRACK_TOKEN={TOKEN}"}},
		{name: "a comment to an unknown host", args: []string{"comment", "https://x.example/issue/NSR-40", "-b", "x"}},
		{name: "a comment to an unknown host with a token", args: []string{"comment", "https://x.example/issue/NSR-40", "-b", "x"}, env: []string{"YTRACK_TOKEN={TOKEN}"}},
		{name: "a comment by URL", args: []string{"comment", "http://{B}/issue/NSR-40", "-b", "x"}},
		{name: "a browser", args: []string{"view", "http://{B}/issue/NSR-40", "--web"}, env: []string{"YTRACK_BROWSER=true"}},
		{name: "a browser on a fenced host", args: []string{"view", "http://{B}/issue/NSR-40", "--web"}, pathsB: "~/work/**"},
		{name: "a browser on an unknown host with a token", args: []string{"view", "https://x.example/issue/NSR-40", "--web"}, env: []string{"YTRACK_TOKEN={TOKEN}", "YTRACK_BROWSER=true"}},
	}
	for name, args := range map[string][]string{
		"comment": {"comment", "NSR-40", "-b", "x"}, "comment with a file": {"comment", "NSR-40", "-b", "![](f.txt)", "--attach", "f.txt"},
		"comment list": {"comment", "list", "NSR-40"}, "comment edit": {"comment", "edit", "NSR-40", "4-1", "-b", "x"},
		"comment delete": {"comment", "delete", "NSR-40", "4-1", "--yes"}, "comment delete for good": {"comment", "delete", "NSR-40", "4-1", "--yes", "--permanent"},
		"comment restore": {"comment", "restore", "NSR-40", "4-1"}, "attach": {"attach", "NSR-40", "f.txt"},
		"attachments": {"attachments", "NSR-40"}, "download": {"download", "NSR-40"}, "activities": {"activities", "NSR-40"}, "watchers": {"watchers", "NSR-40"},
	} {
		flows = append(flows,
			hostFlow{name: name + " from the wrong folder", args: args, dir: "work", pathsA: "~/work/**"},
			hostFlow{name: name + " with a fenced owner", args: args, pathsB: "~/work/**"},
			hostFlow{name: name + " with --host", args: append(args[:len(args):len(args)], "--host", "{A}")},
		)
	}
	for _, f := range flows {
		t.Run(f.name, func(t *testing.T) {
			t.Parallel()
			want := f.run(t, b.golang)
			got := f.run(t, b.rust)
			compare(t, got, want)
			for _, r := range got.requests {
				if !strings.Contains(f.name, "from the wrong folder") {
					break // The user named the host, or the owner is not to be asked.
				}
				if strings.HasPrefix(r, "A POST") || strings.HasPrefix(r, "A DELETE") {
					t.Errorf("wrote to the host that does not own the issue: %s", r)
				}
			}
		})
	}
}

// run runs the command twice, so the second one has the first one's answers
// about projects, and returns both outcomes in one.
func (f hostFlow) run(t *testing.T, bin string) outcome {
	t.Helper()
	first, second := twoServers(t)
	// The keys are sorted, so A is always the first.
	if first.Key() > second.Key() {
		first, second = second, first
		first.Token, second.Token = second.Token, first.Token
	}
	second.SeedSampleIssues()
	second.SeedSampleAttachments()
	second.SeedSampleHistory()
	for _, yt := range []*cmdtest.FakeYouTrack{first, second} {
		yt.Projects = []map[string]any{{"id": "0-1", "shortName": "OPS", "name": "Ops"}}
	}
	second.SeedSampleProjects()
	e := newAuthEnv(t, first, second, "unix:path=/nonexistent/bus")
	hosts := fmt.Sprintf(`default_host: "{A}"
hosts:
  "{A}": {url: "http://{A}", user: jdoe, storage: file, paths: [%q]}
  "{B}": {url: "http://{B}", user: jdoe, storage: file, paths: [%q]}
`, f.pathsA, f.pathsB)
	hosts = strings.ReplaceAll(hosts, `[""]`, "[]")
	tokens := `"{A}": "` + first.Token + `"` + "\n" + `"{B}": "` + second.Token + `"` + "\n"
	for name, text := range map[string]string{"hosts.yml": hosts, "credentials.yml": tokens} {
		if err := os.MkdirAll(e.config(), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(e.config(), name), []byte(e.fill(text)), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(filepath.Join(e.home, f.dir, "f.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	var all outcome
	for range 2 {
		o := e.runIssue(t, bin, f)
		all.stdout += o.stdout
		all.stderr += o.stderr
		all.code = all.code*10 + o.code
		all.requests = append(all.requests, o.requests...)
	}
	return all
}

func (e authEnv) runIssue(t *testing.T, bin string, f hostFlow) outcome {
	t.Helper()
	servers := []*cmdtest.FakeYouTrack{e.a, e.b}
	before := []int{len(e.a.Requests()), len(e.b.Requests())}
	args := []string{"issue"}
	for _, a := range f.args {
		args = append(args, e.fill(a))
	}
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, args...)
	cmd.Dir = filepath.Join(e.home, f.dir)
	cmd.Env = []string{
		"HOME=" + e.home, "PWD=" + cmd.Dir, "PATH=" + os.Getenv("PATH"), "TZ=UTC", "DBUS_SESSION_BUS_ADDRESS=" + e.bus, "XDG_RUNTIME_DIR=" + e.home,
		"YTRACK_CONFIG_DIR=" + e.config(), "YTRACK_CACHE_DIR=" + filepath.Join(e.home, "cache"), "YTRACK_NO_UPDATE_NOTIFIER=1",
	}
	for _, v := range f.env {
		cmd.Env = append(cmd.Env, e.fill(v))
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	clean := strings.NewReplacer(e.a.Key(), "A.HOST", e.b.Key(), "B.HOST", e.home, "HOME").Replace
	o := outcome{stdout: clean(stdout.String()), stderr: clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
	for i, yt := range servers {
		for _, r := range yt.Requests()[before[i]:] {
			o.requests = append(o.requests, string(rune('A'+i))+" "+sent(r))
			if auth := r.Header.Get("Authorization"); auth != "Bearer "+yt.Token {
				t.Errorf("host %c got another host's token", 'A'+i)
			}
		}
	}
	return o
}
