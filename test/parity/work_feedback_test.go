package parity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"math/rand/v2"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"testing"
	"time"
)

// feedbackHome is a home folder with private data in every place feedback
// reads: hosts, logins, a project cache and a project folder. Its hosts are
// tied to another folder and none is the default, so the doctor report contacts
// none of them: some exist.
type feedbackHome struct {
	home, bin, dir string
	// rust and golang are the builds, installed in this home: the doctor report
	// says where the binary is and what kind it is.
	rust, golang string
}

// opener is the program that opens the system's browser.
func opener() string {
	if runtime.GOOS == "darwin" {
		return "open"
	}
	return "xdg-open"
}

const feedbackHosts = `hosts:
  acme.youtrack.cloud: {url: "https://acme.youtrack.cloud", user: jperez, storage: file, paths: ["/none/**"]}
  "tools.example.org/youtrack": {url: "https://tools.example.org/youtrack", user: mlopez, storage: file, paths: ["/none/**"]}
  "10.1.2.3:8080": {url: "http://10.1.2.3:8080", user: "Ana María", storage: file, paths: ["/none/**"]}
`

func newFeedbackHome(t *testing.T) feedbackHome {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the fake programs are shell scripts")
	}
	home, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	h := feedbackHome{home: home, bin: filepath.Join(home, "bin"), dir: filepath.Join(home, "src", "acme-group", "OrbitPortal")}
	now := time.Now().UTC().Format(time.RFC3339)
	for name, text := range map[string]string{
		"bin/.keep":                        "",
		"config/hosts.yml":                 feedbackHosts,
		"config/credentials.yml":           "acme.youtrack.cloud: perm-YQ==.Yg==.s3cr3t\n",
		"cache/projects.json":              fmt.Sprintf(`{"https://acme.youtrack.cloud KRN":{"has":true,"checked":%q},"https://tools.example.org/youtrack IT":{"has":false,"checked":%q}}`, now, now),
		"src/acme-group/OrbitPortal/.keep": "",
	} {
		h.write(t, name, text, 0o600)
	}
	h.rust, h.golang = filepath.Join(home, "exe-r", "ytrack"), filepath.Join(home, "exe-g", "ytrack")
	install(t, false, h.rust)
	install(t, true, h.golang)
	return h
}

func (h feedbackHome) write(t *testing.T, name, text string, mode os.FileMode) {
	t.Helper()
	p := filepath.Join(h.home, name)
	if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(p, []byte(text), mode); err != nil {
		t.Fatal(err)
	}
}

// program puts a shell script on PATH that writes its arguments and its
// standard input to files, with shell builtins only.
func (h feedbackHome) program(t *testing.T, name, first, last string) {
	t.Helper()
	h.write(t, "bin/"+name, `#!/bin/sh
`+first+`
printf '%s\n' "$@" > "`+h.home+`/`+name+`.args"
while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done > "`+h.home+`/`+name+`.stdin"
`+last+"\n", 0o700)
}

func (h feedbackHome) env() []string {
	return []string{
		"HOME=" + h.home, "PWD=" + h.dir, "PATH=" + h.bin, "SHELL=/bin/zsh", "TZ=UTC", "TMPDIR=" + h.home,
		"YTRACK_CONFIG_DIR=" + h.home + "/config", "YTRACK_CACHE_DIR=" + h.home + "/cache",
		"XDG_STATE_HOME=" + h.home + "/state", "XDG_DATA_HOME=" + h.home + "/data", "YTRACK_NO_UPDATE_NOTIFIER=1",
		"DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus", "XDG_RUNTIME_DIR=" + h.home,
		// Should a build ask one of the hosts all the same, it gets nowhere.
		"HTTPS_PROXY=http://127.0.0.1:1", "HTTP_PROXY=http://127.0.0.1:1",
	}
}

var (
	builtFrom   = regexp.MustCompile(`ytrack \S+ \((release|development build)\)`)
	savedBody   = regexp.MustCompile(`ytrack-feedback-[0-9]+\.md`)
	installedIn = regexp.MustCompile(`exe-[rg]`)
	issueLink   = regexp.MustCompile(`https://github\.com/BrainerVirus/youtrack-cli/issues/new\?\S+`)
)

// clean hides what differs by design: the version, where the build is and the
// name of a temporary file.
func (h feedbackHome) clean(s string) string {
	s = issueLink.ReplaceAllStringFunc(s, func(link string) string {
		_, query, _ := strings.Cut(link, "?")
		q, err := url.ParseQuery(query)
		if err != nil {
			return link
		}
		// The order and the escapes of the query matter as well.
		if again := q.Encode(); again != query {
			return link + " is not in Go's form " + again
		}
		return fmt.Sprintf("LINK labels=%v title=%v\n%s", q["labels"], q["title"], strings.Join(q["body"], ""))
	})
	s = installedIn.ReplaceAllString(s, "exe")
	return savedBody.ReplaceAllString(builtFrom.ReplaceAllString(s, "ytrack VERSION"), "SAVED")
}

// run runs one build and adds what the fake programs got and the saved bodies.
func (h feedbackHome) run(t *testing.T, bin string, args []string, env ...string) outcome {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 60*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, append([]string{"feedback"}, args...)...)
	cmd.Dir, cmd.Env = h.dir, append(h.env(), env...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		t.Fatal(err)
	}
	return outcome{stdout: h.clean(stdout.String()), stderr: h.clean(stderr.String()), code: cmd.ProcessState.ExitCode()}
}

// sent reads and removes what a run left behind.
func (h feedbackHome) sent(t *testing.T) []string {
	t.Helper()
	var out []string
	for _, pattern := range []string{"*.args", "*.stdin", "ytrack-feedback-*.md"} {
		files, err := filepath.Glob(filepath.Join(h.home, pattern))
		if err != nil {
			t.Fatal(err)
		}
		for _, f := range files {
			text, err := os.ReadFile(f)
			if err != nil {
				t.Fatal(err)
			}
			info, err := os.Stat(f)
			if err != nil {
				t.Fatal(err)
			}
			mode := ""
			if strings.HasSuffix(f, ".md") {
				mode = info.Mode().String()
			}
			out = append(out, h.clean(fmt.Sprintf("%s %s\n%s", filepath.Base(f), mode, text)))
			if err := os.Remove(f); err != nil {
				t.Fatal(err)
			}
		}
	}
	return out
}

func (h feedbackHome) compare(t *testing.T, args []string, env ...string) outcome {
	t.Helper()
	got := h.run(t, h.rust, args, env...)
	got.requests = h.sent(t)
	want := h.run(t, h.golang, args, env...)
	want.requests = h.sent(t)
	compare(t, got, want)
	return got
}

// private is a report with private data in every field.
func (h feedbackHome) private(more ...string) []string {
	return append([]string{
		"--title", "issue view fails on KRN-42 at acme.youtrack.cloud",
		"--actual", "JPerez got: issue krn-42 not found on ACME.youtrack.cloud; token perm:abc.def.ghi1234567890; in D:\\src\\orbit-portal\\app and " + h.home + "/src/acme-group/x, by jose@acme.com from 10.1.2.3 and [2001:db8::1]:443",
		"--expected", "the issue, as in https://acme.youtrack.cloud/issue/KRN-42?tab=1 or https://tools.example.org/youtrack/api, not https://x.example",
		"--command", "ytrack issue view KRN-42 --comments --host acme.youtrack.cloud",
	}, more...)
}

// TestParityFeedback compares the issue each build shows and sends, with fake
// programs on PATH.
func TestParityFeedback(t *testing.T) {
	t.Parallel()
	const ghOn = `if [ "$1" = auth ]; then echo noise; echo noise >&2; exit 0; fi`
	const ghOff = `if [ "$1" = auth ]; then exit 1; fi`
	t.Run("shown, not sent", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.program(t, "gh", ghOn, "echo created")
		got := h.compare(t, h.private("--dry-run"))
		if !strings.Contains(got.stdout, "no logged-in host is meant for this folder") {
			t.Fatal("the report asks a host that may exist")
		}
		if got.code != 0 || len(got.requests) != 0 || !strings.Contains(got.stdout, "<PROJ-N>") {
			t.Errorf("exit %d, sent %q\n%s", got.code, got.requests, got.stdout)
		}
		for _, secret := range []string{"krn", "acme", "jperez", "ghi1234567890", "tab=1", "orbit", "jose", "2001:db8", "10.1.2", h.home} {
			if strings.Contains(strings.ToLower(got.stdout), secret) {
				t.Errorf("the issue contains %q", secret)
			}
		}
		h.compare(t, h.private())
		h.compare(t, h.private("--dry-run"), "YTRACK_HOST=127.0.0.1:9/yt")
	})
	for _, kind := range []string{"bug", "idea", "question"} {
		for _, title := range []string{"Bug: x", "FEAT: y", "question: z", " plain "} {
			t.Run(kind+" "+title, func(t *testing.T) {
				h := newFeedbackHome(t)
				h.compare(t, []string{"--kind", kind, "--title", title, "--actual", " a\n", "--expected", " ", "--dry-run"})
			})
		}
	}
	t.Run("sent with gh", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.program(t, "gh", ghOn, "echo ' https://github.com/x/1 '")
		got := h.compare(t, h.private("--yes"))
		if got.code != 0 || len(got.requests) != 2 || !strings.Contains(got.requests[0], "--label\nbug\n") {
			t.Errorf("exit %d, sent %q", got.code, got.requests)
		}
		h.compare(t, []string{"--kind", "question", "--title", "why", "--yes"})
	})
	t.Run("gh fails", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.program(t, "gh", ghOn, "echo ' no such repo ' >&2; exit 3")
		if got := h.compare(t, h.private("--yes")); got.code != 1 {
			t.Errorf("exit %d", got.code)
		}
	})
	t.Run("gh is not a program", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.write(t, "bin/gh", "x", 0o600)
		h.program(t, opener(), "", "exit 0")
		h.compare(t, []string{"--title", "x", "--yes"})
	})
	t.Run("gh only in the current folder", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.write(t, "src/acme-group/OrbitPortal/gh", "#!/bin/sh\necho ran > '"+h.home+"/local.args'\n", 0o700)
		h.program(t, opener(), "", "exit 0")
		for _, path := range []string{".:" + h.bin, ":" + h.bin} {
			got := h.compare(t, []string{"--title", "x", "--yes"}, "PATH="+path)
			if strings.Contains(strings.Join(got.requests, ""), "local.args") {
				t.Error("it ran gh from the current folder")
			}
		}
	})
	for _, c := range []struct{ name, launcher, last string }{
		{"the system's browser", opener(), "exit 0"},
		{"a browser that fails", opener(), "exit 4"},
		{"a browser the user chose", "mine", "echo noise; echo noise >&2; exit 0"},
	} {
		t.Run(c.name, func(t *testing.T) {
			h := newFeedbackHome(t)
			h.program(t, "gh", ghOff, "exit 9")
			h.program(t, c.launcher, "", c.last)
			env := []string{"BROWSER="}
			if c.launcher == "mine" {
				env[0] = "BROWSER=mine --new 'a b'"
			}
			got := h.compare(t, []string{"--title", "a & b <c> ü", "--actual", "x+y = 100%", "--yes"}, env...)
			if len(got.requests) != 2 || !strings.Contains(got.requests[0], "LINK labels=[bug]") {
				t.Errorf("sent %q\n%s", got.requests, got.stderr)
			}
			h.compare(t, []string{"--kind", "question", "--title", "why", "--yes"}, env...)
		})
	}
	t.Run("no browser", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.compare(t, []string{"--title", "x", "--yes"})
		h.compare(t, []string{"--title", "x", "--yes"}, "YTRACK_BROWSER=/none/browser")
	})
	t.Run("too long for a link", func(t *testing.T) {
		h := newFeedbackHome(t)
		h.program(t, opener(), "", "exit 0")
		got := h.compare(t, []string{"--title", "hang", "--actual", strings.Repeat("the list hangs while paging. ", 400), "--yes"})
		if len(got.requests) != 3 || !strings.Contains(got.requests[2], "the list hangs") {
			t.Errorf("sent %q", got.requests)
		}
	})
}

// TestParityFeedbackPrompts answers the questions on a terminal.
func TestParityFeedbackPrompts(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name, input string
		args        []string
		code        int
		gh          string // how the GitHub CLI ends
		kept        string // the answers that must be in a file afterwards
	}{
		{"answers and yes", "slow on KRN-1\nit hangs\n\nytrack issue list -q x\ny\n", nil, 0, "", ""},
		{"answers and no", "slow\n\nfast\n\nn\n", nil, 2, "", "Title: slow\nWhat did you expect? fast\n"},
		{"no answer to the last question", "slow\n\n\n\n\x04", nil, 2, "", "Title: slow\n"},
		{"the end of the input midway", "slow\nit hangs\n\x04", nil, 2, "", "Title: slow\nWhat happened? it hangs\n"},
		{"a refused issue", "slow\n\n\n\ny\n", nil, 1, "exit 4", "Title: slow\n"},
		{"no title", "\n\n\n\n", nil, 1, "", ""},
		{"no title but more", "\nit hangs\n\n\n", nil, 1, "", "What happened? it hangs\n"},
		{"some flags", "expected\nq\ny\n", []string{"--title", "t", "--actual", "a"}, 0, "", ""},
		{"only flags", "n\n", []string{"--title", "t", "--actual", "a", "--expected", "b", "--command", "c"}, 2, "", ""},
		{"the end of the input", "\x04", []string{"--title", "t"}, 2, "", ""},
		{"dry run", "a\nb\n\n", []string{"--title", "t", "--dry-run"}, 0, "", ""},
	} {
		t.Run(c.name, func(t *testing.T) {
			h := newFeedbackHome(t)
			h.program(t, "gh", `if [ "$1" = auth ]; then exit 0; fi`, "echo created\n"+c.gh)
			var got [2]outcome
			for i, bin := range []string{h.rust, h.golang} {
				// script and stty come from the real PATH; the build gets its own.
				env := append(h.env(), "PATH="+os.Getenv("PATH"))
				args := append([]string{"-c", `PATH="$0"; export PATH; exec "$@"`, h.bin, bin, "feedback"}, c.args...)
				got[i] = onTerminal(t, "/bin/sh", 100, c.input, env, args)
				got[i].stdout, got[i].requests = h.clean(strings.ReplaceAll(got[i].stdout, "\r\n", "\n")), h.sent(t)
			}
			compare(t, got[0], got[1])
			if got[1].code != c.code {
				t.Errorf("exit %d, want %d\n%s", got[1].code, c.code, got[1].stdout)
			}
			said := strings.Contains(got[1].stdout, "! the feedback was not sent; your text is saved in ")
			var kept string
			for _, f := range got[1].requests {
				if strings.HasPrefix(f, "SAVED -rw-------\n") {
					_, kept, _ = strings.Cut(f, "\n")
				}
			}
			if kept != c.kept || said != (c.kept != "") {
				t.Errorf("kept %q, want %q\n%s", kept, c.kept, got[1].stdout)
			}
		})
	}
}

// TestParityFeedbackPastes has what people paste into a bug report, and what must be left of it.
func TestParityFeedbackPastes(t *testing.T) {
	t.Parallel()
	h := newFeedbackHome(t)
	pem := "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA7base64/line+with/slashes/9w0BAQEFAASCBKcw\nMIIEpAIBAAKCAQEA7base64/line+with\n-----END RSA PRIVATE KEY-----"
	cut := strings.TrimSuffix(pem, "\n-----END RSA PRIVATE KEY-----")
	pastes := [][2]string{
		{"curl -u jsmith:Hunter2 x", "curl -u <user>:<secret> x"},
		{"curl --user=admin:P4ss x", "curl --user=<user>:<secret> x"},
		{"curl --user 'me@a.b:p:w' x", "curl --user '<user>:<secret>' x"},
		{"docker run -u 1000:1000 x", "docker run -u 1000:1000 x"},
		{"git push -u origin main", "git push -u origin main"},
		{`-H "Authorization: token abcDEF1" x`, `-H "Authorization: token <token>" x`},
		{"authorization: Zm9vOmJhcg1", "authorization: <token>"},
		{"authorization: the request was refused", "authorization: the request was refused"},
		{"Authorization: token missing", "Authorization: token missing"},
		{`-H "Cookie: JSESSIONID=node0a; YTSESSION=b" x`, `-H "Cookie: <secret>" x`},
		{"Set-Cookie: a=b; Path=/", "Set-Cookie: <secret>"},
		{"the cookie: not sent", "the cookie: not sent"},
		{"/x;jsessionid=node0abc", "/x;jsessionid=<secret>"},
		{pem + " end", "<secret> end"},
		{cut + "\nthen it failed", "<secret>\nthen it failed"},
		{"MIIEpAIBAAKCAQEA7base64/line+with/slashes/9w0BAQEFAASCBKcwAbC1234", "<secret>"},
		{"sk_live_abcdef1234567890", "<token>"},
		{"tool --password Hunter2 --verbose", "tool --password <secret> --verbose"},
		{"tool --api-key 'a b'", "tool --api-key '<secret> b'"},
		{"ytrack auth login --with-token now", "ytrack auth login --with-token now"},
		{"the --token flag is ignored", "the --token flag is ignored"},
		{"my password is Tr0ub4dor, sorry", "my password is <secret> sorry"},
		{"la contraseña es Tr0ub4dor", "la contraseña es <secret>"},
		{"the password is 8 characters long", "the password is 8 characters long"},
		{"the token is rejected", "the token is rejected"},
		{"the token is utf8-encoded and the secret is base64", "the token is utf8-encoded and the secret is base64"},
		{"JSESSIONID=null", "JSESSIONID=null"},
		{"the token is base64:RkFLRXRva2VuMTIz", "the token is <secret>"},
		{"the password is es2024-FAKEsummer!", "the password is <secret>"},
		{strings.Repeat("aB3dE6gH/", 8), "<secret>"},
		{strings.Repeat("-----BEGIN A-----", 3), "<secret><secret><secret>"},
		{"login jsmith password Hunter2", "login <user> password <secret>"},
		{"the login page password field", "the login page password field"},
		{"max_token_count=4096 and TOKEN_LENGTH=64", "max_token_count=4096 and TOKEN_LENGTH=64"},
		{"dial tcp: lookup youtrack.acme.in: no such host", "dial tcp: lookup <host>: no such host"},
		{"Host: youtrack.acme.sh", "Host: <host>"},
		{"cannot reach youtrack.acme.ru", "cannot reach <host>"},
		{"see scripts/build.test.sh and main.rs:42", "see scripts/build.test.sh and main.rs:42"},
	}
	const between = "\n~~\n"
	var texts []string
	for _, p := range pastes {
		texts = append(texts, p[0])
	}
	for _, bin := range []string{h.golang, h.rust} {
		o := h.run(t, bin, []string{"--title=x", "--actual=START" + between + strings.Join(texts, between) + between + "END", "--dry-run"})
		got := strings.Split(o.stdout, between)
		if len(got) != len(pastes)+2 {
			t.Fatalf("%s: %d texts, want %d\n%s%s", bin, len(got), len(pastes)+2, o.stdout, o.stderr)
		}
		for i, p := range pastes {
			if got[i+1] != p[1] {
				t.Errorf("%s: %q becomes\n%q, want\n%q", filepath.Base(bin), p[0], got[i+1], p[1])
			}
		}
	}
}

// TestParityFeedbackScrub compares the scrubbed text of many random mixes of
// private names, addresses, paths, tokens and words that must stay.
func TestParityFeedbackScrub(t *testing.T) {
	t.Parallel()
	h := newFeedbackHome(t)
	mangled := strings.NewReplacer("/", "-", ".", "-").Replace(h.home)
	parts := []string{
		"acme.youtrack.cloud", "ACME.YouTrack.cloud:443", "https://acme.youtrack.cloud/issue/KRN-7?tab=x#y", "https://acme.youtrack.cloud:x/a", "acme", "Acme's", "acmeish", "http://10.1.2.3:8080/api", "10.1.2.3", "10.1.2.3:8080", "tools.example.org/youtrack", "HTTPS://Tools.Example.org/youtrack/a%20b/ü", "other.myjetbrains.com",
		"https://github.com/BrainerVirus/youtrack-cli/issues/1?a=b", "git@github.com:BrainerVirus/youtrack-cli.git", "git@gitlab.example:team/app.git", "ssh://git@h.example/x", "git+ssh://u:p@h.example/x", "https://u:p@acme.youtrack.cloud/x", "git://h.example/a", "ftp://h.example", "http://[::1]:80/x", "https://%zz/", "http://h/%zz", "x://", "http://10.1.2.3:8080:", "https://acme.youtrack.cloud:", "http://::1/x", "ssh://git@h.example:team/app.git", "https://u:p@h.example:1:2/x", "ftp://a:b:c",
		"jperez", "JPEREZ", "jperez2", "mlopez", "Ana María", "ana maría", "jose@acme.com", "José@Ácme.com", "a@10.1.2.3", "token@10.0.0.5:8080", "a@b", "x@y.z1",
		"KRN", "krn", "KRN-1", "krn-22", "KRNL", "IT", "it", "It", "IT-3", "Zq2-5", "zq2", "utf-8", "SHA-256", "a-1", "A1_B-9",
		"perm:a.b.c", "perm-YQ==.Yg==.s3cr3t", "Bearer abc.def", "basic  dXNlcg==", "token: hunter2", "token: GET", "password=\"x y\"", "API_KEY = 'zzz'", "secret:none", "api-key:required", strings.Repeat("a1", 16), strings.Repeat("ab", 16), strings.Repeat("a1", 15) + "x",
		h.home, h.home + "/x.txt", strings.ToUpper(h.home), strings.ReplaceAll(h.home, "/", "\\"), mangled, mangled + "-src-app", "/home/other/x", "/Users/Other", "C:\\Users\\Ana\\x", "c:/users/ana", "-home-x-y-z", "C--Users-x-y", "go-home-early",
		"OrbitPortal", "orbit-portal", "ORBIT_PORTAL", "orbitportal", "orbitportals", "/srv/orbitportal/x", "-a-orbitportal-b", "acme-group", "AcmeGroup", "acme group", "src", "ytrack", "youtrack-cli",
		"2001:db8::1", "fe80::1%eth0", "::1", "::", "12:30:45", "1.2.3.4.5", "256.1.1.1", "01.2.3.4", "1:2:3:4:5:6:7:8", "a:b:c",
		"?a=b&c=d", "?a b", "why?x=", "user", "PROJ", "<user>", "$1", "${1}", "\\", "`", "日本語", "ß", "ſ", "\u212a", "é",
		"ß" + mangled + "-src-app", "İ" + mangled, "ﬁ-home-other-src", "ǰ-Users-other-dev-x", "Baſic dXNlcg==", "paſsword: hunter2", "toolſ.example.org", "x.myjetbrainſ.com", "C:\\Uſers\\Ana\\x", "/uſers/ana/x",
		// Marks and signs that are no letters, and so end a word.
		"มีjperez", "jperez\u0e35", "มีKRN", "KRN\u0e35", "มีOrbitPortal", "OrbitPortal\u0e35", "ⒶAna María", "acme\u0301", "ⅣKRN-5", "\u00a0", "\u2028", "0", "42",
		// Private data ytrack was told nothing about, or glued to other text.
		"my_token=abc", "YOUTRACK_TOKEN=abc", "db-password: x", "dbPassword: 'a b, c'", "{\\\"token\\\":\\\"abc\\\"}", "secret_key := x", "Token::parse", "TOKEN_PROD=x", "TOKEN_LENGTH=64", "token-store: file", "pass", "*", ".repo.org", ".acme.com", "db.internal", "secret::a=b", "token == \"\"", "/api/users/me", "now.local()", "api.Example", "self.lexer.at", "host = \"db1\"", "token: missing.", "token => \"\"", "AWS_SECRET_ACCESS_KEY=x", "old_pass=1", "xperm:a.b", "PERM:am9obg==.x", "glpat-abcdefghij0123456789", "basic auth", "Bearer tokens",
		"curl -u ana:x1", "--user=ana:x1", "-u 10:20", "Authorization: token", "authorization:", "Cookie: a=b; c=d", "cookie: x", "jsessionid=", "--password", "--api-key", "--with-token", "password is", "contraseña es", "Tr0ub4dor", "Hunter2,", "login ana password", "x1", "_count=4096", "max_token_sizes=12345", "-----BEGIN RSA PRIVATE KEY-----", "-----END RSA PRIVATE KEY-----", "MIIEpAIBAAKCAQEA", strings.Repeat("aB3/", 16), "sk_live_abcdef1234567890", "sk-" + strings.Repeat("a1", 16), "Host: ", "youtrack.acme.in", "a.b.sh:80", "youtrack.acme.ru", "x.id",
		"internal.example", "db.internal.example:5432", "gitlab.acme.com", "wiki.empresa.cl", "acme.io", "nas.local", "settings.local", "files.zone:80", "HÖST.internal.example", "日本.example", "host", "Server ", "dial tcp ", "dial tcp: lookup ", "hostname=", "proxy: ", "buildbox", "localhost:80", ".com", "github.com", "api.github.com/x", "docs.rs", "main.rs:42", "config.yml", ".issue.summary", "os.Args", "u.Host", "a.b.io(",
		"https://[::1]:80/secretpath", "https://u:p@[fe80::1]/x", "https://[a]/x", "http://höst.example/x", "https://日本.example:80/x", "std::fs::read", "ip:fe80::1", "f32::a",
		"Kim", "ßKim", "Ana", "MAÑANA", "mañana", "éAcmeGroup", "É", "的", "ª", "ʰ", "Ⅳ", "²", "\u0301", "ǅ", "ñ", "Ñ", "zq", "ZQ-1", "KRN的", "éKRN", "KRNé", "éjperez",
		"x-home-sam-src-acme", "9-home-sam-work-x", "x.-home-sam-acme", "_-Users-sam-x", "xC--Users-sam-Documents-acme", "all-users-can-read", "\x01", ";", "(x)",
	}
	joins := []string{" ", " ", " ", "\n", ", ", ".", "", "-", "_", "/", ":", "(", ")", "'", "\"", "=", "@", "?", "\t", "<", ">"}
	r := rand.New(rand.NewPCG(5, 6)) // repeatable inputs
	gate := make(chan struct{}, runtime.GOMAXPROCS(0))
	const between = "\n~~\n"
	for i := range few(120) {
		// Many texts in one issue: each run of the Go build also makes the checks.
		var texts []string
		for range 25 {
			var line strings.Builder
			for range 1 + r.IntN(7) {
				line.WriteString(parts[r.IntN(len(parts))] + joins[r.IntN(len(joins))])
			}
			texts = append(texts, line.String())
		}
		title := parts[r.IntN(len(parts))] + " " + parts[r.IntN(len(parts))]
		t.Run(fmt.Sprint(i), func(t *testing.T) {
			t.Parallel()
			gate <- struct{}{}
			defer func() { <-gate }()
			args := []string{"--title=" + title, "--actual=" + strings.Join(texts, between), "--dry-run"}
			got, want := h.run(t, h.rust, args), h.run(t, h.golang, args)
			ours, theirs := strings.Split(got.stdout, between), strings.Split(want.stdout, between)
			if len(ours) != len(theirs) || got.code != want.code {
				t.Fatalf("exit %d, %d texts, want %d, %d\n%s", got.code, len(ours), want.code, len(theirs), got.stderr)
			}
			for i := range ours {
				if ours[i] != theirs[i] {
					t.Errorf("%q:\n%q\nwant:\n%q", texts[min(i, len(texts)-1)], ours[i], theirs[i])
				}
			}
		})
	}
}

// TestParityFeedbackCommand compares the command line in the issue. Nothing
// here runs: each line is only text for --command.
func TestParityFeedbackCommand(t *testing.T) {
	t.Parallel()
	h := newFeedbackHome(t)
	for _, line := range []string{
		"ytrack", "ytrack --help", "ytrack issue view --help KRN-1", "ytrack issue list -h", "ytrack --version", "ytrack -v x", "ytrack help issue", "ytrack completion bash",
		"ytrack issue ls -q 'project: KRN' --json id,summary --limit 5 --all", "ytrack issue list --json=a@b --json a:b --limit=x --limit 007", "ytrack issue list -qx -L 5 -L5 -L=5",
		"ytrack workitem ls KRN-1 list --since 2026-10-01 -a me", "ytrack issue nope view KRN-1", "ytrack issue view -- KRN-1 -x", "ytrack issue view - KRN-1", "ytrack issue view --comments 5 KRN-1", "ytrack issue view --comments=5",
		"ytrack auth paths add /x --add /y --host a", "ytrack auth paths --add /x", "ytrack auth login --with-token=true", "ytrack doctor --json", "ytrack feedback --kind bug --title x", "ytrack api /issues -X POST -f a=b --paginate",
		"/usr/bin/ytrack tag list", `C:\bin\ytrack.exe tag list`, `C:\\bin\\ytrack.exe tag list`, "issue view KRN-1", "sudo ytrack issue view", "ytrack issue view \"a b\" 'c", "ytrack issue\nview\tKRN-1", "ytrack issue view krn-1x", "ytrack issue create -p KRN -s x --field 'State=Open'",
		"ytrack issue list --nope=1 --nope 1 -Z", "ytrack --host a --debug issue list", "ytrack --host=a", "ytrack issue activities KRN-1 --category CustomFieldCategory", "ytrack = - ' ' \\", "ytrack __complete issue",
	} {
		t.Run(line, func(t *testing.T) {
			got := h.compare(t, []string{"--title", "x", "--command", line, "--dry-run"})
			if !strings.Contains(got.stdout, "### Command") {
				t.Error("no command in the issue")
			}
		})
	}
}
