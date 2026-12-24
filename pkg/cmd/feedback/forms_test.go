package feedback

import "testing"

// formsScrubber scrubs the two tables below, which the tests of
// rust/src/feedback/scrub.rs hold as well.
var formsScrubber = Scrubber{
	Home:     "/home/alex",
	Hosts:    []string{"https://acme.youtrack.cloud", "acme.youtrack.cloud", "http://[2001:db8::7]:80", "[2001:db8::7]:80"},
	People:   []string{"alex", "Kim", "Ana", "Jordan Example"},
	Machine:  "orbit-laptop",
	Projects: []string{"KRN", "ZQ", "IT"},
	Dirs:     []string{"AcmeGroup"},
}

func TestScrubUnknownForms(t *testing.T) {
	for _, tc := range []struct{ in, want string }{
		// a keyword joined to another word
		{"my_token=abc", "my_token=<secret>"},
		{"YOUTRACK_TOKEN=abc", "YOUTRACK_TOKEN=<secret>"},
		{"db-password: x", "db-password: <secret>"},
		{"db_password: x", "db_password: <secret>"},
		{"accessToken: abc", "accessToken: <secret>"},
		{"AWS_SECRET_ACCESS_KEY=abc", "AWS_SECRET_ACCESS_KEY=<secret>"},
		{"client_secret = 'a b c'", "client_secret = '<secret>'"},
		{`{"dbPassword":"correct horse, battery"}`, `{"dbPassword":"<secret>"}`},
		{`{\"token\":\"abc\"}`, `{\"token\":\"<secret>"}`},
		{"password2=abc", "password2=<secret>"},
		{"token := abc", "token := <secret>"},
		{"token => abc", "token => <secret>"},
		{"DB_PASS=abc", "DB_PASS=<secret>"},
		{"ssh_passphrase=abc", "ssh_passphrase=<secret>"},
		// permanent tokens
		{"xperm:a.b.c", "x<token>"},
		{"PERM:am9obg==.x", "<token>"},
		{"my_perm-am9obg==.x", "my_<token>"},
		{"glpat-abcdefghij0123456789", "<token>"},
		// servers
		{"internal.example", "<host>"},
		{"db.internal.example:5432", "<host>:5432"},
		{"on db.internal.example.", "on <host>."},
		{"gitlab.acme.com/team/secret-app", "<host>/<path>"},
		{"gitlab.acme.com:team/secret-app.git", "<host>:<path>"},
		{"wiki.empresa.cl and empresa.cl", "<host> and <host>"},
		{"nas.local, build.corp, ci.lan", "<host>, <host>, <host>"},
		{"dial tcp: lookup buildbox on 192.0.2.1:53: no such host", "dial tcp: lookup <host> on <ip>:53: no such host"},
		{"dial tcp buildbox:9000: refused", "dial tcp <host>:9000: refused"},
		{"host acme.io, server: files.acme", "host <host>, server: <host>"},
		{"--host=buildbox", "--host=<host>"},
		{"proxy.zone.acme:3128", "<host>:3128"},
		{"src/db.internal.example/x", "src/<host>/<path>"},
		{"alex.internal.example", "<host>"},
		{"höst.internal.example", "<host>"},
		{"https://höst.example/secretpath", "<url>"},
		{"https://日本.example/secretpath", "<url>"},
		{"https://[::1]:80/secretpath", "<url>"},
		{"https://[fe80::1%25eth0]/secretpath?a=b", "<url>"},
		{"https://u:p@[::1]:80/secretpath", "<url>"},
		{"http://[2001:db8::7]:80/issue/KRN-1", "http://<host-2>/issue/<PROJ-N>"},
		{"addr:fe80::1 and x", "addr:<ip> and x"},
		{"db.internal.example(primary)", "<host>(primary)"},
		{"TOKEN_PROD=abc", "TOKEN_PROD=<secret>"},
		{"api_key_prod=abc", "api_key_prod=<secret>"},
		{"password: a,b", "password: <secret>"},
		{"token::x_token=abc", "token:<secret>"},
		{"web.db.internal and db.internal", "<host> and <host>"},
		{"NO_PROXY=*.acme.org,.acme.com", "NO_PROXY=*.<host>,.<host>"},
		{"host db1.acme:80ª", "host <host>:80ª"},
		// names next to a letter outside ASCII
		{"éAcmeGroup", "é<path>"},
		{"ÉAcmeGroup的", "É<path>的"},
		{"éacme-group", "é<path>"},
		{"ßKim", "ß<user>"},
		{"的kim的", "的<user>的"},
		{"ÉKim", "É<user>"},
		{"éAcme的", "é<host-1>的"},
		{"éOrbit-Laptop", "é<machine>"},
		// home folders made into one name
		{"x-home-sam-src-acme-site", "x~-<path>"},
		{"9-home-sam-src-acme-site", "9~-<path>"},
		{"x.-home-sam-acme-site", "x.~-<path>"},
		{"x_-Users-sam-acme-site", "x_~-<path>"},
		{"xC--Users-sam-Documents-acme", "x~-<path>"},
		// project keys
		{"éKRN, KRN的, krn的", "é<PROJ>, <PROJ>的, <PROJ>的"},
		{"KRNé", "<PROJ>é"},
		{"zq and Zq", "<PROJ> and <PROJ>"},
		{"的zq", "的<PROJ>"},
	} {
		t.Run("given "+tc.in+", it hides the private part", func(t *testing.T) {
			got := formsScrubber.Scrub(tc.in)
			if got != tc.want {
				t.Errorf("Scrub(%q)\n got %q\nwant %q", tc.in, got, tc.want)
			}
		})
	}
}

// Harmless technical text a bug report needs.
func TestScrubKeepsTechnicalText(t *testing.T) {
	for _, in := range []string{
		// commands and flags
		"ytrack issue list --json id,summary --limit 5", "ytrack auth login --with-token", "ytrack --host is ignored", "--dry-run and --yes",
		"git rebase --onto main", "cargo test --locked", "go test -race ./...", "make lint-workflows", "ytrack api /issues -X POST --paginate",
		// files
		"main.rs", "main.rs:42:7", "scrub.go:120", "config.yml", "hosts.yml:3", "docker-compose.local.yml", "~/.local/share/ytrack", "settings.local", "config.yml.example",
		".env.example", "install.sh and install.ps1", "ytrack.exe", "Cargo.lock:12", "libssl.so.3", "feedback.test", "index.d.ts", "README.md:10", "server main.go:12", "host config.yml",
		// versions and numbers
		"0.11.0", "1.2.3", "v0.10.1", "go1.27.1", "server 1.2.3", "ytrack 0.11.0 (release), linux/amd64", "took 1.5s", "HTTP/1.1 404", "12:30:45", "0.10.1..0.11.0",
		// modules and names in code
		"github.com/BrainerVirus/youtrack-cli", "github.com/spf13/cobra.(*Command).execute", "golang.org/x/sys/unix", "gopkg.in/yaml.v3", "docs.rs/ureq", "crates.io", "std::fs::read", "Cache::add", "a::b", "Token::parse(x)",
		"os.Args", "http.Client.Do", "u.Host is empty", "strings.Builder", "res.data.at(0)", "internal/youtrack/transport", "serde_json::Value", "now.local()", "api.Example", "if token == \"\" {", "token => \"\"", "cannot reach /api/users/me", "offset: self.lexer.at", "let host = punycode(x)", "--with-token: no token on standard input",
		// ytrack's own hosts and documentation
		"api.github.com", "https://github.com/BrainerVirus/youtrack-cli/issues", "brainervirus.github.io/youtrack-cli", "www.jetbrains.com/help/youtrack", "*.youtrack.cloud", "raw.githubusercontent.com", "rekor.sigstore.dev",
		// jq
		".issue.summary", ".[] | .issue.summary", ".repo.org", ".items[0].name", ".token == null", "select(.state.name)", ".issue.fields.de",
		// configuration keys
		"default_host: none", "storage: keyring", "hosts.default.storage", "timeout: 30",
		// error text and prose
		"token-store: keyring", "TOKEN_LENGTH=64", "token rejected", "token: missing", "token: missing.", "the token: not found", "my_token: expired", "invalid token", "a password is required", "host not found", "server error: 500", "lookup failed: no such host",
		"dial tcp: connection refused", "basic usage", "basic auth failed", "Bearer token rejected", "localhost:8080", "dial tcp localhost:8080: refused", "exit status 1", "permission denied", "panic: runtime error: index out of range [3] with length 3",
		"go-home-early", "take-home-pay", "work-from-home-policy", "all-users-can-read", "mañana, campaña y banana", "MAÑANA", "élan", "it is on", "see e.g. the docs", "i.e. nothing", "node.js", "x86_64.rpm", "no TTY: use --yes",
	} {
		t.Run("given "+in+", it stays", func(t *testing.T) {
			if got := formsScrubber.Scrub(in); got != in {
				t.Errorf("Scrub(%q) = %q", in, got)
			}
		})
	}
}
