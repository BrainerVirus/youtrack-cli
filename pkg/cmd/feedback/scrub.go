package feedback

import (
	"net"
	"net/url"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"unicode"
)

// Scrubber removes private data from text bound for a public issue: work
// data never leaves the machine. Each rule replaces what it finds with a
// placeholder:
//
//	tokens (perm:…, perm-…, Bearer …, token=…), long secret-like strings  <token>, <secret>
//	URLs on a known host: scheme, <host-N> and path; any query string     ?<query>
//	other URLs and any URL with a user, except into this repository       <url>
//	scp-style git remotes, and ssh:// or git+ssh:// URLs with a user      <remote>
//	e-mail addresses, whole (before any host rule)                        <user>
//	the home folder in any case, slash or symlink form, and any /home/x,
//	/Users/x, C:\Users\x                                                  ~
//	a mangled home folder (-home-name-…, C--Users-name-…) and its tail    ~-<path>
//	a path holding the project folder's name, and that name (or a
//	project-like parent's under the home folder) as a word in any case,
//	with -, _, . or blanks between its parts or none                      <path>
//	known YouTrack hosts (URL, host key, host name), other
//	*.youtrack.cloud and *.myjetbrains.com names                          <host-N>, <host>
//	IPv4 and IPv6 addresses                                               <ip>
//	logins, full names, the OS user name                                  <user>
//	the machine's host name, with any domain after it                     <machine>
//	issue IDs (APP-123, app-123) in any case, then known project short
//	names (any case from three letters on)                                <PROJ-N>, <PROJ>
//
// It cannot recognize what it does not know: names of other people and of
// saved searches in free text stay, so the preview must be read.
type Scrubber struct {
	// Home is the home folder.
	Home string
	// Hosts are the YouTrack hosts, as service URLs or host keys; their
	// order numbers them, and a URL and its host key share a number.
	Hosts []string
	// People are logins, full names and the OS user name.
	People []string
	// Machine is this computer's host name.
	Machine string
	// Projects are known project short names.
	Projects []string
	// Dirs are the names of the folders being worked in (the current
	// folder's name); any path holding one is private.
	Dirs []string
}

// The patterns compile on first use, not at package init: init runs on every
// ytrack command, and these (\p{L} classes above all) cost more to compile
// than any other package's init.
var (
	tokenRe  = lazyRegexp(`\bperm[:-][A-Za-z0-9+/=._:-]+`)
	bearerRe = lazyRegexp(`(?i)\b(bearer|basic)\s+[A-Za-z0-9+/=._~-]+`)
	secretKV = lazyRegexp(`(?i)\b(token|password|passwd|secret|api[_-]?key)(["']?\s*[:=]\s*["']?)([^\s"',&]+)`)
	longRe   = lazyRegexp(`[A-Za-z0-9_+=-]{32,}`)
	urlRe    = lazyRegexp("\\b[A-Za-z][A-Za-z0-9+.-]*://[^\\s\"'<>()\\[\\]{}`]+")
	queryRe  = lazyRegexp("\\?[A-Za-z0-9_.%~+\\[\\]-]+=[^\\s\"'<>()`]*")
	cloudRe  = lazyRegexp(`(?i)\b[a-z0-9][a-z0-9-]*\.(youtrack\.cloud|myjetbrains\.com)\b`)
	// emailRe ends in a label that starts with a letter, so user@192.0.2.1
	// is an address, not an e-mail.
	emailRe = lazyRegexp(`[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(\.[\p{L}\p{N}-]+)*\.\p{L}[\p{L}\p{N}-]*`)
	// remoteRe is an scp-style git remote: user@host:path with a / or .git,
	// so a check id such as token@host:8080 is not one.
	remoteRe = lazyRegexp(`\b[A-Za-z0-9._-]+@[A-Za-z0-9.-]+:([A-Za-z0-9._~-]+/[A-Za-z0-9._~/-]+|[A-Za-z0-9._~-]+\.git\b)`)
	// mangledRe is any user's home folder mangled into one name, with
	// what follows it: -home-x-…, -Users-x-…, C--Users-x-….
	mangledRe = lazyRegexp(`(?i)(^|[^A-Za-z0-9._-])(?:[a-z]-)?-(?:home|Users)-[A-Za-z0-9._]+(-[A-Za-z0-9._-]*)?`)
	homesRe   = lazyRegexp(`(?i)(/home/|/Users/|\b[A-Z]:[\\/]Users[\\/])[^/\\\s"'` + "`" + `]+`)
	ipv4Re    = lazyRegexp(`\b[0-9]{1,3}(\.[0-9]{1,3}){3}\b`)
	ipv6Re    = lazyRegexp(`[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*`)
	tokenSep  = lazyRegexp("[^\\s\"'`()<>\\[\\]{},;]+")
	issueIDRe = lazyRegexp(`(?i)\b([A-Z][A-Z0-9_]+)-[0-9]+\b`)
)

// lazyRegexp returns a func that compiles expr once, on its first call.
func lazyRegexp(expr string) func() *regexp.Regexp {
	return sync.OnceValue(func() *regexp.Regexp { return regexp.MustCompile(expr) })
}

// notSecret are values after "token:", "password=" and the like that are
// prose or settings, never a credential: HTTP verbs, auth schemes, empty
// markers. Any other value is replaced, even a plain word.
var notSecret = map[string]bool{
	"get": true, "post": true, "put": true, "patch": true, "delete": true, "head": true, "options": true,
	"bearer": true, "basic": true,
	"true": true, "false": true, "null": true, "nil": true, "none": true, "empty": true, "unset": true,
	"missing": true, "invalid": true, "expired": true, "required": true,
}

// ownRepo is the only URL kept as is: a link into ytrack's own repository.
const ownRepo = "https://github.com/BrainerVirus/youtrack-cli"

// notIssue are prefixes of NAME-123 words that are not issue IDs, unless a
// known project has that name.
var notIssue = map[string]bool{
	"utf": true, "sha": true, "x86": true, "rfc": true, "iso": true, "md": true, "crc": true,
	"aes": true, "rsa": true, "ecdsa": true, "ed25519": true, "ipv": true, "tls": true,
	"ssl": true, "http": true, "win": true, "amd": true, "arm": true, "go": true, "rc": true,
	"beta": true, "alpha": true, "pre": true, "cve": true, "ghsa": true,
}

// Scrub returns s with every private item replaced.
func (sc Scrubber) Scrub(s string) string {
	// Rules write sentinels (\x00<n>\x00, no letters) that later rules
	// cannot match; they become the placeholders at the end.
	var marks []string
	mark := func(placeholder string) string {
		marks = append(marks, placeholder)
		return "\x00" + strconv.Itoa(len(marks)-1) + "\x00"
	}
	s = strings.ReplaceAll(s, "\x00", "")
	s = tokenRe().ReplaceAllStringFunc(s, func(string) string { return mark("<token>") })
	s = bearerRe().ReplaceAllStringFunc(s, func(m string) string {
		return bearerRe().FindStringSubmatch(m)[1] + " " + mark("<token>")
	})
	s = secretKV().ReplaceAllStringFunc(s, func(m string) string {
		g := secretKV().FindStringSubmatch(m)
		if notSecret[strings.ToLower(g[3])] {
			return m // a plain word: "the token: GET /api/…"
		}
		return g[1] + g[2] + mark("<secret>")
	})
	s = longRe().ReplaceAllStringFunc(s, func(m string) string {
		if secretLike(m) {
			return mark("<secret>")
		}
		return m
	})
	hosts := sc.hostNames()
	s = urlRe().ReplaceAllStringFunc(s, func(m string) string { return scrubURL(m, hosts, mark) })
	s = remoteRe().ReplaceAllStringFunc(s, func(m string) string {
		if strings.Contains(m, ":BrainerVirus/youtrack-cli") {
			return mark(m) // kept, and safe from the e-mail rule
		}
		return mark("<remote>")
	})
	s = queryRe().ReplaceAllStringFunc(s, func(string) string { return "?" + mark("<query>") })
	s = emailRe().ReplaceAllStringFunc(s, func(string) string { return mark("<user>") })
	for _, h := range homeForms(sc.Home) {
		if strings.ContainsAny(h, `/\`) {
			s = replaceFold(s, h, "~")
			continue
		}
		re := regexp.MustCompile(`(?i)` + regexp.QuoteMeta(h) + `(-[A-Za-z0-9._-]*)?([^A-Za-z0-9._-]|$)`)
		s = re.ReplaceAllStringFunc(s, func(m string) string {
			g := re.FindStringSubmatch(m)
			return mangledTail(g[1], mark) + g[2]
		})
	}
	s = homesRe().ReplaceAllString(s, "~")
	s = mangledRe().ReplaceAllStringFunc(s, func(m string) string {
		g := mangledRe().FindStringSubmatch(m)
		return g[1] + mangledTail(g[2], mark)
	})
	s = sc.scrubDirPaths(s, mark)
	s = sc.scrubDirNames(s, mark)
	for _, h := range hosts {
		if h.word {
			s = replaceWord(s, h.name, mark(h.placeholder))
		} else {
			s = replaceFold(s, h.name, mark(h.placeholder))
		}
	}
	s = cloudRe().ReplaceAllStringFunc(s, func(string) string { return mark("<host>") })
	ip := func(m string) string {
		if t := strings.Trim(m, ".:"); len(t) >= 3 && net.ParseIP(t) != nil {
			return strings.Replace(m, t, mark("<ip>"), 1)
		}
		return m
	}
	s = ipv4Re().ReplaceAllStringFunc(s, ip)
	s = ipv6Re().ReplaceAllStringFunc(s, ip)
	people := slices.Clone(sc.People)
	slices.SortFunc(people, func(a, b string) int { return len(b) - len(a) })
	for _, p := range people {
		if p = strings.TrimSpace(p); len(p) >= 3 && hasLetter(p) {
			s = replaceWord(s, p, mark("<user>"))
		}
	}
	if len(sc.Machine) >= 3 && hasLetter(sc.Machine) {
		// Its first label with whatever domain follows it, then the whole
		// name (when that label is too short to scrub alone).
		if short, _, _ := strings.Cut(sc.Machine, "."); len(short) >= 3 && hasLetter(short) {
			s = replaceBetween(s, "(?i)", regexp.QuoteMeta(short)+`(?:\.[A-Za-z0-9-]*[A-Za-z0-9])*`, mark("<machine>"))
		}
		s = replaceWord(s, sc.Machine, mark("<machine>"))
	}
	projects := slices.Clone(sc.Projects)
	known := func(key string) bool {
		return slices.ContainsFunc(projects, func(p string) bool { return strings.EqualFold(p, key) })
	}
	s = issueIDRe().ReplaceAllStringFunc(s, func(m string) string {
		key := issueIDRe().FindStringSubmatch(m)[1]
		if notIssue[strings.ToLower(key)] && !known(key) {
			return m
		}
		if !known(key) {
			projects = append(projects, key)
		}
		return mark("<PROJ-N>")
	})
	slices.SortFunc(projects, func(a, b string) int { return len(b) - len(a) })
	for _, p := range projects {
		switch {
		case !hasLetter(p) || len(p) < 2:
		case len(p) == 2:
			// A two-letter key in lower case reads as a word (it, on).
			s = replaceWordCase(s, p, mark("<PROJ>"))
		default:
			s = replaceWord(s, p, mark("<PROJ>"))
		}
	}
	for i := len(marks) - 1; i >= 0; i-- {
		s = strings.ReplaceAll(s, "\x00"+strconv.Itoa(i)+"\x00", marks[i])
	}
	return s
}

// homeForms returns the spellings of the home folder: as given, with the
// other slash, with symbolic links resolved (macOS /var → /private/var), and
// mangled into one name the way agents name session folders
// (/home/me → -home-me), longest first.
func homeForms(home string) []string {
	if len(home) <= 1 {
		return nil
	}
	forms := []string{home}
	if r, err := filepath.EvalSymlinks(home); err == nil && r != home {
		forms = append(forms, r)
	}
	for _, f := range slices.Clone(forms) {
		forms = append(forms, strings.ReplaceAll(f, `\`, "/"), strings.ReplaceAll(f, "/", `\`),
			strings.NewReplacer("/", "-", `\`, "-", ":", "-", ".", "-").Replace(f))
	}
	slices.SortFunc(forms, func(a, b string) int { return len(b) - len(a) })
	return slices.Compact(forms)
}

// scrubDirPaths turns every path (a word with / or \, or a mangled -a-b
// name) that holds one of Dirs into <path>, links into ytrack's repository
// excepted.
func (sc Scrubber) scrubDirPaths(s string, mark func(string) string) string {
	for _, d := range sc.Dirs {
		if len(d) < 3 {
			continue
		}
		low := strings.ToLower(d)
		s = tokenSep().ReplaceAllStringFunc(s, func(w string) string {
			lw := strings.ToLower(w)
			if !strings.Contains(lw, low) || strings.Contains(lw, "brainervirus/youtrack-cli") ||
				(!strings.ContainsAny(w, `/\`) && !strings.HasPrefix(w, "-")) {
				return w
			}
			return mark("<path>")
		})
	}
	return s
}

// mangledTail is what a mangled home folder becomes: ~, and when a name
// follows it (-Documents-acme-app), -<path>.
func mangledTail(tail string, mark func(string) string) string {
	if strings.Trim(tail, "-") == "" {
		return "~" + tail
	}
	return "~-" + mark("<path>")
}

// genericDirs are folder names that say nothing about a project; they are
// never scrubbed as words.
var genericDirs = map[string]bool{
	"documents": true, "projects": true, "project": true, "src": true, "source": true, "sources": true,
	"code": true, "dev": true, "development": true, "work": true, "personal": true, "repos": true,
	"repositories": true, "git": true, "github": true, "gitlab": true, "workspace": true,
	"workspaces": true, "desktop": true, "downloads": true, "home": true, "users": true, "go": true,
	"pkg": true, "tmp": true, "temp": true, "sandbox": true, "lab": true, "labs": true, "apps": true,
	"app": true, "oss": true, "private": true, "public": true, "misc": true, "playground": true,
	"clients": true, "worktrees": true, "cmd": true, "internal": true, "lib": true, "bin": true,
	"build": true, "docs": true, "test": true, "tests": true, "scripts": true, "web": true,
	// ytrack's own names are public.
	"ytrack": true, "youtrack": true, "youtrackcli": true,
}

// projectLike reports whether a folder's name may name a project: not
// hidden, three characters or more, and not a generic folder name.
func projectLike(name string) bool {
	parts := nameParts(name)
	return len(name) >= 3 && !strings.HasPrefix(name, ".") && len(parts) > 0 &&
		!genericDirs[strings.ToLower(strings.Join(parts, ""))]
}

// nameParts splits a folder name into its words: at -, _, ., blanks and
// lower-to-upper case changes (AcmeSecretProj → Acme, Secret, Proj).
func nameParts(name string) []string {
	var parts []string
	var cur []rune
	runes := []rune(name)
	for i, r := range runes {
		if !unicode.IsLetter(r) && !unicode.IsDigit(r) {
			if len(cur) > 0 {
				parts, cur = append(parts, string(cur)), nil
			}
			continue
		}
		if len(cur) > 0 && unicode.IsUpper(r) {
			prev := runes[i-1]
			if unicode.IsLower(prev) || unicode.IsDigit(prev) ||
				(unicode.IsUpper(prev) && i+1 < len(runes) && unicode.IsLower(runes[i+1])) {
				parts, cur = append(parts, string(cur)), nil
			}
		}
		cur = append(cur, r)
	}
	if len(cur) > 0 {
		parts = append(parts, string(cur))
	}
	return parts
}

// scrubDirNames turns each project-like name in Dirs, standing as a word
// in any case and with any of -, _, ., a blank or nothing between its
// parts, into <path>.
func (sc Scrubber) scrubDirNames(s string, mark func(string) string) string {
	names := slices.Clone(sc.Dirs)
	slices.SortFunc(names, func(a, b string) int { return len(b) - len(a) })
	for _, d := range names {
		if !projectLike(d) {
			continue
		}
		quoted := make([]string, 0, 4)
		for _, p := range nameParts(d) {
			quoted = append(quoted, regexp.QuoteMeta(p))
		}
		re := regexp.MustCompile(`(?i)(^|[^\p{L}\p{N}])` + strings.Join(quoted, `[-_. ]?`) + `($|[^\p{L}\p{N}])`)
		repl := "${1}" + strings.ReplaceAll(mark("<path>"), "$", "$$") + "${2}"
		for next := re.ReplaceAllString(s, repl); next != s; next = re.ReplaceAllString(s, repl) {
			s = next
		}
	}
	return s
}

func hasLetter(s string) bool { return strings.IndexFunc(s, unicode.IsLetter) >= 0 }

// secretLike reports whether a long run of token characters looks like a
// secret: it mixes letters and digits.
func secretLike(s string) bool {
	var letter, digit bool
	for _, r := range s {
		letter = letter || unicode.IsLetter(r)
		digit = digit || unicode.IsDigit(r)
	}
	return letter && digit
}

// hostName is a spelling of a known host and its placeholder.
type hostName struct {
	name, placeholder string
	// word: replace name only as a whole word (a Cloud instance name).
	word bool
}

// hostNames returns every spelling of the known hosts (service URL, host
// key with its path, bare host name, and a Cloud instance's name), longest
// first so a URL is replaced before its host name.
func (sc Scrubber) hostNames() []hostName {
	var out []hostName
	number := map[string]int{} // host key -> its placeholder number
	for _, h := range sc.Hosts {
		raw := strings.TrimRight(h, "/")
		key := raw
		u, err := url.Parse(raw)
		isURL := err == nil && u.Host != ""
		if isURL {
			key = u.Host + strings.TrimRight(u.Path, "/")
		}
		key = strings.ToLower(key)
		if number[key] == 0 {
			number[key] = len(number) + 1
		}
		ph := "<host-" + strconv.Itoa(number[key]) + ">"
		if isURL {
			out = append(out, hostName{raw, ph, false})
		}
		out = append(out, hostName{key, ph, false})
		name, _, _ := strings.Cut(key, "/")
		out = append(out, hostName{name, ph, false})
		if host, _, _ := strings.Cut(name, ":"); host != name {
			out = append(out, hostName{host, ph, false})
		}
		if inst, _, ok := strings.Cut(name, "."); ok && cloudRe().MatchString(name) && len(inst) >= 3 {
			out = append(out, hostName{inst, ph, true})
		}
	}
	slices.SortStableFunc(out, func(a, b hostName) int { return len(b.name) - len(a.name) })
	return out
}

// scrubURL keeps a link into ytrack's repository (without its query),
// turns a URL on a known host into its scheme, placeholder and path, and
// any other URL into <url>.
func scrubURL(raw string, hosts []hostName, mark func(string) string) string {
	trail := ""
	for strings.HasSuffix(raw, ".") || strings.HasSuffix(raw, ",") || strings.HasSuffix(raw, ";") {
		trail, raw = raw[len(raw)-1:]+trail, raw[:len(raw)-1]
	}
	u, err := url.Parse(raw)
	if err != nil {
		return mark("<url>") + trail
	}
	if u.User != nil {
		// A user (and maybe a password) names a person or account.
		if strings.Contains(u.Scheme, "ssh") || u.Scheme == "git" {
			return mark("<remote>") + trail
		}
		return mark("<url>") + trail
	}
	query := ""
	if u.RawQuery != "" {
		query = "?" + mark("<query>")
	}
	if raw == ownRepo || strings.HasPrefix(raw, ownRepo+"/") {
		u.RawQuery, u.Fragment = "", ""
		return u.String() + query + trail
	}
	for _, h := range hosts {
		if !h.word && (strings.EqualFold(u.Host, h.name) || strings.EqualFold(u.Hostname(), h.name)) {
			return u.Scheme + "://" + mark(h.placeholder) + u.EscapedPath() + query + trail
		}
	}
	return mark("<url>") + trail
}

// replaceFold replaces every case-insensitive occurrence of old in s.
func replaceFold(s, old, repl string) string {
	if old == "" {
		return s
	}
	re := regexp.MustCompile(`(?i)` + regexp.QuoteMeta(old))
	return re.ReplaceAllLiteralString(s, repl)
}

// replaceWord replaces old in s where it stands as a whole word (not inside
// a longer name or path element), in any case.
func replaceWord(s, old, repl string) string { return replaceWordRe(s, "(?i)", old, repl) }

// replaceWordCase is replaceWord in old's case only: project short names
// are upper case, and a lower-case word like "ri" is not one.
func replaceWordCase(s, old, repl string) string { return replaceWordRe(s, "", old, repl) }

func replaceWordRe(s, flags, old, repl string) string {
	return replaceBetween(s, flags, regexp.QuoteMeta(old), repl)
}

// replaceBetween replaces the pattern core in s where it stands between
// non-name characters or the text's ends.
func replaceBetween(s, flags, core, repl string) string {
	re := regexp.MustCompile(flags + `(^|[^\p{L}\p{N}_])(?:` + core + `)($|[^\p{L}\p{N}_])`)
	for {
		next := re.ReplaceAllString(s, "${1}"+strings.ReplaceAll(repl, "$", "$$")+"${2}")
		if next == s {
			return s
		}
		s = next
	}
}
