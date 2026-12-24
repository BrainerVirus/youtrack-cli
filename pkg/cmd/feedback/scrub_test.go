package feedback

import (
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/spf13/cobra"
)

func TestScrub(t *testing.T) {
	sc := Scrubber{
		Home:     "/home/jperez",
		Hosts:    []string{"https://acme.youtrack.cloud", "acme.youtrack.cloud", "https://tools.example.org/youtrack", "tools.example.org/youtrack"},
		People:   []string{"jperez", "Juana Pérez", "jdoe", "John Doe"},
		Machine:  "jp-thinkpad.corp.example.org",
		Projects: []string{"KRN", "OPS"},
		Dirs:     []string{"orbit-ops-app"},
	}
	for _, tc := range []struct{ name, in, want string }{
		{
			"a Cloud issue URL with a query", "https://acme.youtrack.cloud/issue/APP-123?tab=comments",
			"https://<host-1>/issue/<PROJ-N>?<query>",
		},
		{
			"a Server URL under a path", "see https://tools.example.org/youtrack/api/issues?fields=id,summary.",
			"see https://<host-2>/youtrack/api/issues?<query>.",
		},
		{
			"a host key in an error", "ytrack: issue KRN-42 not found on acme.youtrack.cloud (or you cannot see it)",
			"ytrack: issue <PROJ-N> not found on <host-1> (or you cannot see it)",
		},
		{"the Cloud instance's name alone", "the acme instance", "the <host-1> instance"},
		{"a host key with a path", "tools.example.org/youtrack chosen as the default host", "<host-2> chosen as the default host"},
		{"a second host's URL and key", "https://tools.example.org/youtrack or TOOLS.example.org/youtrack", "https://<host-2>/youtrack or <host-2>"},
		{"an unknown Cloud host", "other.youtrack.cloud and x.myjetbrains.com", "<host> and <host>"},
		{"an unknown URL", "proxy https://proxy.internal:8080/a?b=c failed", "proxy <url> failed"},
		{
			"a link into ytrack's repository keeps its path", "https://github.com/BrainerVirus/youtrack-cli/issues/12?x=1",
			"https://github.com/BrainerVirus/youtrack-cli/issues/12?<query>",
		},
		{
			"a permanent token", "Authorization: Bearer perm:am9obg==.NDYtMQ==.aBcDeFgHiJkLmNoPqRsTuV",
			"Authorization: Bearer <token>",
		},
		{"a dashed permanent token", "token perm-am9obg==.dGVzdA==.s3cr3tT0k3nValue leaked", "token <token> leaked"},
		{"a key-value secret", `password: "hunter2"`, `password: "<secret>"`},
		{"a plain-word key-value secret", "password: hunter and TOKEN=Get2", "password: <secret> and TOKEN=<secret>"},
		{"an HTTP verb after token: stays", "with the token: GET /api/issues and GET /api/users", "with the token: GET /api/issues and GET /api/users"},
		{"empty markers and auth schemes stay", "secret: none, password=null, token: Bearer, api_key: required", "secret: none, password=null, token: Bearer, api_key: required"},
		{"a long secret-like string", "key 3f9a7c1e5b2d4a6c8e0f1a3b5c7d9e1f2a4b", "key <secret>"},
		{"the home folder", "/home/jperez/work/example-corp/app", "~/work/example-corp/app"},
		{"logins and full names", "logged in as jdoe (John Doe), assigned to Juana Pérez", "logged in as <user> (<user>), assigned to <user>"},
		{"a login inside a word stays", "jdoesnt", "jdoesnt"},
		{"an e-mail address", "mail juana.perez@example-corp.com now", "mail <user> now"},
		{"the machine name", "on jp-thinkpad and jp-thinkpad.corp.example.org", "on <machine> and <machine>"},
		{"a known project alone", "project: KRN and OPS #Unresolved", "project: <PROJ> and <PROJ> #Unresolved"},
		{"a project seen in an issue ID", "APP-1 is in APP", "<PROJ-N> is in <PROJ>"},
		{"a word that is not a project stays", "KRNL and OPSEC", "KRNL and OPSEC"},
		{"placeholders are never rescrubbed", "user jdoe user", "user <user> user"},
		{"an scp-style git remote", "origin git@gitlab.example-corp.com:team/web-app.git (fetch)", "origin <remote> (fetch)"},
		{"a check id on a host with a port", "token@10.0.0.5:8080", "token@<ip>:8080"},
		{"ytrack's own remote", "git@github.com:BrainerVirus/youtrack-cli.git", "git@github.com:BrainerVirus/youtrack-cli.git"},
		{"the home folder in another case", "/HOME/JPEREZ/.config/ytrack", "~/.config/ytrack"},
		{"a mangled home folder", "~/.claude/projects/-home-jperez-work-app/x.jsonl", "~/.claude/projects/~-<path>/x.jsonl"},
		{"a Windows home folder", `C:\Users\Juana\AppData\Local\ytrack`, `~\AppData\Local\ytrack`},
		{"another user's macOS home", "/Users/someone/src", "~/src"},
		{"the user name in any case", "JPEREZ and Jperez", "<user> and <user>"},
		{"the machine name in any case", "JP-THINKPAD", "<machine>"},
		{"an IPv6 address", "dial tcp [2001:db8::1]:443 and fe80::1ff:fe23:4567:890a failed", "dial tcp [<ip>]:443 and <ip> failed"},
		{"an IPv4 address", "dial tcp 192.0.2.10:9000: refused", "dial tcp <ip>:9000: refused"},
		{"a time is not an address", "at 14:57:01 on 2026-12-10", "at 14:57:01 on 2026-12-10"},
		{"a path holding the project folder's name", `D:\src\orbit-ops-app\main.go and /mnt/c/orbit-ops-app/x`, "<path> and <path>"},
		{"the project folder's name alone", "orbit-ops-app and OrbitOpsApp", "<path> and <path>"},
	} {
		t.Run("given "+tc.name+", it scrubs it", func(t *testing.T) {
			if got := sc.Scrub(tc.in); got != tc.want {
				t.Errorf("Scrub(%q)\n got %q\nwant %q", tc.in, got, tc.want)
			}
		})
	}
	t.Run("given a project named like a placeholder word, it terminates and keeps placeholders whole", func(t *testing.T) {
		sc := Scrubber{People: []string{"user"}, Projects: []string{"PROJ", "N"}}
		if got := sc.Scrub("user PROJ-1 PROJ"); got != "<user> <PROJ-N> <PROJ>" {
			t.Errorf("got %q", got)
		}
	})
}

func TestScrubCommand(t *testing.T) {
	root := &cobra.Command{Use: "ytrack"}
	root.PersistentFlags().String("host", "", "")
	issue := &cobra.Command{Use: "issue"}
	list := &cobra.Command{Use: "list", Aliases: []string{"ls"}}
	list.Flags().StringP("query", "q", "", "")
	list.Flags().String("json", "", "")
	list.Flags().Int("limit", 30, "")
	list.Flags().Bool("all", false, "")
	view := &cobra.Command{Use: "view"}
	view.Flags().Bool("comments", false, "")
	issue.AddCommand(list, view)
	root.AddCommand(issue)
	for _, tc := range []struct{ in, want string }{
		{
			`ytrack issue list -q 'project: KRN for: me' --json idReadable,summary --limit 5 --all`,
			`ytrack issue list -q <value> --json idReadable,summary --limit 5 --all`,
		},
		{
			`ytrack --host acme.youtrack.cloud issue view KRN-42 --comments`,
			`ytrack --host <value> issue view <PROJ-N> --comments`,
		},
		{`issue view https://acme.youtrack.cloud/issue/KRN-42`, `ytrack issue view <arg>`},
		{
			`/usr/local/bin/ytrack issue ls --query="State: Open" --host=acme.youtrack.cloud`,
			`ytrack issue list --query=<value> --host=<value>`,
		},
		{`ytrack issue list APP-1 view`, `ytrack issue list <PROJ-N> <arg>`},
		{`ytrack issue list --secret-flag x`, `ytrack issue list <flag> <arg>`},
		{`ytrack issue view -- APP-1`, `ytrack issue view -- <arg>`},
	} {
		t.Run("given "+tc.in+", it keeps only names and safe values", func(t *testing.T) {
			if got := scrubCommand(root, tc.in); got != tc.want {
				t.Errorf("got  %q\nwant %q", got, tc.want)
			}
		})
	}
	t.Run("given quotes and escapes, it splits like a shell", func(t *testing.T) {
		got := splitWords(`a 'b c' "d \" e" f\ g`)
		want := []string{"a", "b c", `d " e`, "f g"}
		if strings.Join(got, "|") != strings.Join(want, "|") {
			t.Errorf("got %q", got)
		}
	})
}

// TestScrubLeaks holds the leaks an independent review found, one finding
// per group, with invented data only.
func TestScrubLeaks(t *testing.T) {
	sc := Scrubber{
		Home:     "/home/alex",
		Hosts:    []string{"https://tools.example.org/youtrack", "tools.example.org/youtrack", "https://acme.youtrack.cloud", "acme.youtrack.cloud"},
		People:   []string{"alex", "Alex Example"},
		Machine:  "box",
		Projects: []string{"NSR"},
		Dirs:     []string{"acme-secret-proj"},
	}
	for _, tc := range []struct{ name, in, want string }{
		// 1. an e-mail address is scrubbed whole, before any host rule
		{"an e-mail on a known host's instance name", "mail jose@acme.com now", "mail <user> now"},
		{"an e-mail with accents in the local part", "mail jose.garcía@empresa.es now", "mail <user> now"},
		{"an e-mail with accents on both sides", "mail José@Ácme.com now", "mail <user> now"},
		{"an upper-case accented e-mail", "mail ÁLVARO@Ñandú.com now", "mail <user> now"},
		{"an e-mail with umlauts", "mail Ünal.Öz@sub.example.com now", "mail <user> now"},
		{"an e-mail in upper case", "JOSE@ACME.COM", "<user>"},
		{"an e-mail on a known host", "ops@tools.example.org", "<user>"},
		{"a check id on an address is not an e-mail", "check@203.0.113.7:8080", "check@<ip>:8080"},
		// 2. a mangled home folder takes the rest of its name with it
		{"a mangled home folder's tail", "-home-alex-Documents-projects-work-acme-ri", "~-<path>"},
		{"a mangled home folder in a path", "~/.claude/projects/-home-alex-work-app/x.jsonl", "~/.claude/projects/~-<path>/x.jsonl"},
		{"another user's mangled home folder", "in -home-sam-src-acme-site today", "in ~-<path> today"},
		{"a mangled macOS home folder", "-Users-sam-dev-shop", "~-<path>"},
		{"a word with home in it stays", "go-home-early and -homework-", "go-home-early and -homework-"},
		// 3. the project folder's name in any spelling
		{"the folder name in camel case", "AcmeSecretProj broke", "<path> broke"},
		{"the folder name joined", "acmesecretproj", "<path>"},
		{"the folder name in snake case", "ACME_SECRET_PROJ=1", "<path>=1"},
		{"the folder name as is", "in acme-secret-proj.", "in <path>."},
		// 4. issue IDs and project keys in any case
		{"a lower-case issue ID", "see nsr-41", "see <PROJ-N>"},
		{"a lower-case known project", "project: nsr", "project: <PROJ>"},
		{"an unknown mixed-case issue ID and its project", "Zq2-5 is in zq2", "<PROJ-N> is in <PROJ>"},
		{"encodings and hashes are not issue IDs", "utf-8, sha-256, x86-64, rfc-3339", "utf-8, sha-256, x86-64, rfc-3339"},
		// 5. a query string outside a URL
		{"a bare query string", "sent ?foo=bar&user=jdoe to it", "sent ?<query> to it"},
		{"a question mark in prose stays", "why? it=fine", "why? it=fine"},
		// 6. a URL with credentials goes whole
		{"an ssh URL with a user and password", "ssh://deploy:hunter2@git.example.org/team/app.git", "<remote>"},
		{"an https URL with a user on a known host", "https://deploy@tools.example.org/youtrack/issues", "<url>"},
		{"a git URL without a user", "git://git.example.org/team/app.git", "<url>"},
		// 7. the machine's full name
		{"the machine's full name", "on box.corp.example now", "on <machine> now"},
		{"the machine name ends a sentence", "on box.", "on <machine>."},
	} {
		t.Run("given "+tc.name+", it scrubs it", func(t *testing.T) {
			if got := sc.Scrub(tc.in); got != tc.want {
				t.Errorf("Scrub(%q)\n got %q\nwant %q", tc.in, got, tc.want)
			}
		})
	}
	t.Run("given the folder name in any spelling, every spelling is scrubbed", func(t *testing.T) {
		for _, dir := range []string{"acme-secret-proj", "AcmeSecretProj", "ACME_SECRET_PROJ", "acme.secret.proj"} {
			sc := Scrubber{Dirs: []string{dir}}
			for _, in := range []string{"AcmeSecretProj", "acmesecretproj", "ACME_SECRET_PROJ", "acme-secret-proj", "Acme Secret Proj"} {
				if got := sc.Scrub("x " + in + " y"); got != "x <path> y" {
					t.Errorf("dir %q: Scrub(%q) = %q", dir, in, got)
				}
			}
			for _, in := range []string{"acme-secret-project", "acmesecretprojects", "acme-secret-proj2"} {
				if got := sc.Scrub(in); got != in {
					t.Errorf("dir %q: a longer name %q became %q", dir, in, got)
				}
			}
		}
	})
	t.Run("given ytrack's own repository as the folder, its name stays", func(t *testing.T) {
		sc := Scrubber{Dirs: []string{"youtrack-cli"}}
		in := "https://github.com/BrainerVirus/youtrack-cli/issues and youtrack-cli"
		if got := sc.Scrub(in); got != in {
			t.Errorf("got %q", got)
		}
	})
	t.Run("given a Windows home, its mangled form takes its tail", func(t *testing.T) {
		sc := Scrubber{Home: `C:\Users\alex`}
		if got := sc.Scrub(`C--Users-alex-src-acme-site`); got != "~-<path>" {
			t.Errorf("got %q", got)
		}
	})
}

// "pc" is too short to go by itself, so only the whole name does.
func TestScrubMachineWithAShortLabel(t *testing.T) {
	sc := Scrubber{Machine: "pc.corp.example"}
	if got, want := sc.Scrub("on PC.corp.example, a pc."), "on <machine>, a pc."; got != want {
		t.Errorf("got %q, want %q", got, want)
	}
}

func TestProjectDirs(t *testing.T) {
	home := filepath.Join(string(filepath.Separator)+"home", "alex")
	for _, tc := range []struct {
		name, wd string
		want     []string
	}{
		{"a project under generic folders", filepath.Join(home, "Documents", "projects", "work", "acme-group", "ri"), []string{"ri", "acme-group"}},
		{"a project's sub-folder", filepath.Join(home, "src", "AcmeSecretProj", "cmd", "server"), []string{"server", "AcmeSecretProj"}},
		{"hidden folders", filepath.Join(home, ".config", "acme-tool"), []string{"acme-tool"}},
		{"a folder outside home", filepath.Join(string(filepath.Separator)+"srv", "acme-ops", "app"), []string{"app"}},
		{"the home folder itself", home, []string{"alex"}},
	} {
		t.Run("given "+tc.name+", it names the folder and its project-like parents", func(t *testing.T) {
			got := projectDirs(home, tc.wd)
			slices.Sort(got[1:])
			want := slices.Clone(tc.want)
			slices.Sort(want[1:])
			if !slices.Equal(got, want) {
				t.Errorf("projectDirs(%q) = %q, want %q", tc.wd, got, want)
			}
		})
	}
}

// The patterns compile lazily, so a broken one would panic only when a
// feedback report reaches it; compile every one here.
func TestScrubPatternsCompile(t *testing.T) {
	for _, re := range []func() *regexp.Regexp{
		tokenRe, bearerRe, secretKV, longRe, urlRe, queryRe, cloudRe, emailRe, remoteRe,
		mangledRe, homesRe, ipv4Re, ipv6Re, tokenSep, issueIDRe,
		smallRe, pathRe, gluedHomeRe, bareHostRe, lookupRe, hostValueRe,
	} {
		if re().String() == "" {
			t.Error("a pattern is empty")
		}
	}
}
