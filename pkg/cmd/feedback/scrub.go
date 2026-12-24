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
	"unicode/utf8"
)

// Scrubber removes private data from text bound for a public issue: work
// data never leaves the machine. Each rule replaces what it finds with a
// placeholder:
//
//	tokens (perm:…, perm-…, Bearer …), the value of a key that ends in
//	token, password, secret and the like, long secret-like strings        <token>, <secret>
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
//	names of other servers (see bareHostRe) and the path after one        <host>, <path>
//	IPv4 and IPv6 addresses                                               <ip>
//	logins, full names, the OS user name                                  <user>
//	the machine's host name, with any domain after it                     <machine>
//	issue IDs (APP-123, app-123) in any case, then known project short
//	names (in any case, but for two letters that are a word: it, on)      <PROJ-N>, <PROJ>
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
	// tokenRe is a permanent token, also right after other text, or a
	// token of GitHub, GitLab, Slack, AWS and other services, or a JSON web token.
	tokenRe  = lazyRegexp(`(?i:perm)[:-][A-Za-z0-9+/=._:-]+|\b(?:gh[opsur]_|github_pat_|glpat-|xox[abeprs]-|AKIA|eyJ|[srp]k_(?:live|test)_|whsec_|dop_v1_|shp(?:at|ss)_|xapp-|gl(?:rt|dt|cbt|ptt)-|lin_api_)[A-Za-z0-9_.-]{10,}|\b(?:sk-|npm_|hf_|pypi-|SG\.|ya29\.|AIza|ATATT)[A-Za-z0-9_.=-]{30,}`)
	bearerRe = lazyRegexp(`(?i)\b(bearer|basic)\s+([A-Za-z0-9+/=._~-]+)`)
	// secretKV is a key that ends in one of these words (my_token,
	// AWS_SECRET_ACCESS_KEY) or, right before =, has more after it
	// (TOKEN_PROD=x), what separates it from its value, and the value: all of
	// it when it is in quotes.
	secretKV = lazyRegexp(`(?i)((?:token|password|passwd|passphrase|secret|[_-]pass|[_-]pwd|(?:api|access|private|secret)[_-]?key)[0-9]*)` +
		`((?:\\?["'])?\s*(?::=|=>|={1,3}|:)\s*|[_-][A-Za-z0-9_-]+=)(?:("[^"\n]+"|'[^'\n]+')|((?:\\?["'])?)([^\s"',&]+(?:,[^\s"',&]+)*))`)
	// pemRe is the start of a key or certificate with the lines after it, and
	// pemEndRe its end; base64Re is a line of one.
	pemRe    = lazyRegexp(`-----BEGIN [A-Z0-9 ]+-----(?:(?:\s|\\n)+[A-Za-z0-9+/=]{16,})*`)
	pemEndRe = lazyRegexp(`-----END [A-Z0-9 ]+-----`)
	// encodingRe starts words that say how a token is written.
	encodingRe = lazyRegexp(`(?i)^(?:utf-?[0-9]+|base[0-9]+|sha-?[0-9]+|md5|rs[0-9]+|hs[0-9]+|es[0-9]+|x509|oauth2)(?:[^A-Za-z0-9]|$)`)
	base64Re   = lazyRegexp(`[A-Za-z0-9+/]{60,}={0,2}`)
	// What headers, command lines and sentences hold: the words before, then
	// the secret.
	cookieRe  = lazyRegexp(`(?i)\b((?:set-)?cookie["']?\s*:\s*["']?)([^\s"'=;]+=[^\n"']*)`)
	sessionRe = lazyRegexp(`(?i)\b([a-z_]*sess(?:ion)?_?id=)([^\s;"'&,\x00]+)`)
	authRe    = lazyRegexp(`(?i)\b((?:proxy-)?authorization["']?\s*[:=]\s*["']?)((?:token|key|api-?key|digest|negotiate|ntlm|oauth|hawk)\s+)?([^\s"',\x00]+)`)
	loginRe   = lazyRegexp(`(^|\s)(-[uU]\s*|--(?:proxy-)?user(?:=|\s+))(["']?)([^\s"':\x00]+):([^\s"'\x00]+)`)
	flagRe    = lazyRegexp(`(?i)(\B--?(?:[a-z0-9]+-)*(?:password|passwd|passphrase|pass|token|secret|(?:api|access|private|secret)-?key)[ \t]+["']?)([A-Za-z0-9_+/=.@!#%^*$][^\s"'\x00]*)`)
	saidRe    = lazyRegexp(`(?i)\b((?:password|passphrase|passwd|pwd|token|secret|contraseña|clave|senha)[ \t]+(?:is|was|es|era|é)[ \t]*:?[ \t]*["'` + "`" + `]?)([^\s"'` + "`" + `\x00]{6,})`)
	netrcRe   = lazyRegexp(`(?i)\b(login\s+)([^\s\x00]+)(\s+password\s+)([^\s\x00]+)`)
	countRe   = lazyRegexp(`(?i)[_-](?:count|limit|length|len|size|ttl|timeout|age|max|min)s?=$`)
	digitsRe  = lazyRegexp(`^[0-9]+$`)
	longRe    = lazyRegexp(`[A-Za-z0-9_+=-]{32,}`)
	// urlRe is a URL; brackets are part of it only around an IPv6 address.
	urlRe   = lazyRegexp("\\b[A-Za-z][A-Za-z0-9+.-]*://(?:(?:[^\\s\"'<>()\\[\\]{}`/]*@)?\\[[0-9A-Fa-f.]*:[^\\s\"'<>()\\[\\]{}`]*\\][^\\s\"'<>()\\[\\]{}`]*|[^\\s\"'<>()\\[\\]{}`]+)")
	queryRe = lazyRegexp("\\?[A-Za-z0-9_.%~+\\[\\]-]+=[^\\s\"'<>()`]*")
	cloudRe = lazyRegexp(`(?i)\b[a-z0-9][a-z0-9-]*\.(youtrack\.cloud|myjetbrains\.com)\b`)
	// emailRe ends in a label that starts with a letter, so user@192.0.2.1
	// is an address, not an e-mail.
	emailRe = lazyRegexp(`[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(\.[\p{L}\p{N}-]+)*\.\p{L}[\p{L}\p{N}-]*`)
	// remoteRe is an scp-style git remote: user@host:path with a / or .git,
	// so a check id such as token@host:8080 is not one.
	remoteRe = lazyRegexp(`\b[A-Za-z0-9._-]+@[A-Za-z0-9.-]+:([A-Za-z0-9._~-]+/[A-Za-z0-9._~/-]+|[A-Za-z0-9._~-]+\.git\b)`)
	// mangledRe is any user's home folder mangled into one name, with
	// what follows it: -home-x-…, -Users-x-…, C--Users-x-….
	mangledRe = lazyRegexp(`(?i)(^|[^A-Za-z0-9-])(?:[a-z]-)?-(?:home|Users)-[A-Za-z0-9._]+(-[A-Za-z0-9._-]*)?`)
	// gluedHomeRe is one after a letter, digit or dash, where a word such as
	// go-home-early may be meant: a usual folder must follow the name.
	gluedHomeRe = lazyRegexp(`([A-Za-z0-9-])(?:[A-Z]-)?-(?:home|Users)-[A-Za-z0-9._]+(?:-[A-Za-z0-9._]+)?--?` +
		`(?:(?i:documents|desktop|downloads|projects?|repos?|src|source|code|dev|git|github|gitlab|workspaces?|appdata|library|config)\b|work-)[A-Za-z0-9._-]*`)
	homesRe   = lazyRegexp(`(?i)(/home/|/Users/|\b[A-Z]:[\\/]Users[\\/])[^/\\\s"'` + "`" + `]+`)
	ipv4Re    = lazyRegexp(`\b[0-9]{1,3}(\.[0-9]{1,3}){3}\b`)
	ipv6Re    = lazyRegexp(`([G-Zg-z_]?)([0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*)([G-Zg-z_]?)`)
	smallRe   = lazyRegexp(`^[0-9]{1,3}$`)
	pathRe    = lazyRegexp(`^:[A-Za-z_][^=]*$`)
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
	"no": true, "not": true, "rejected": true, "revoked": true, "denied": true, "unknown": true, "failed": true, "malformed": true, "wrong": true,
}

// authWords follow "basic" and "bearer" in prose.
var authWords = wordSet(`auth authentication authorization token tokens header headers scheme credentials login usage example examples`)

// proseWords follow "--token" in a sentence about it.
var proseWords = wordSet(`flag flags option options argument arguments parameter value values is are was were and or in to of on for from with does did do has have when then but as at by it not no if`)

// shortWords are words, commands, units and file extensions of two letters.
// A project's short name of two letters that is one of them goes only as the
// project writes it (IT, not it).
var shortWords = wordSet(`ah al am an as at be by de do eh el en es go ha he hi if in is it la le lo me mi my ni no of oh ok on or
	os se si so su te to tu un up us va ve vs we ya yo
	ad ai bz cc cd ci cp cs db dd ds eq fd fn fs gb gh gt gz hs id io ip jq js kb kt lf ln ls lt mb md ml mm ms mv nb ne nl
	ns pc pl pr ps py qa rb rc rm rs rx sh so tb ts tx tz ui vb vi vm vt wc xz eg ie pt
	h1 h2 h3 k8 s3 u8 v1 v2 v3 v4`)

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
	s = scrubKeys(s, mark)
	s = replaceGroups(cookieRe(), s, func(g []string) string { return g[1] + mark("<secret>") })
	s = tokenRe().ReplaceAllStringFunc(s, func(string) string { return mark("<token>") })
	s = replaceGroups(bearerRe(), s, func(g []string) string {
		if authWords[strings.ToLower(g[2])] {
			return g[0]
		}
		return g[1] + " " + mark("<token>")
	})
	s = scrubPhrases(s, mark)
	s = replaceGroups(secretKV(), s, func(g []string) string {
		quote, value := g[4], g[5]
		if g[3] != "" {
			quote, value = g[3][:1], g[3][1:len(g[3])-1]
		}
		if notSecret[strings.ToLower(strings.TrimRight(value, ".;:!?)"))] {
			return g[0] // a plain word: "the token: GET /api/…"
		}
		if quote == "" && (strings.HasSuffix(g[2], ":") && pathRe().MatchString(value) || strings.Trim(value, "=>") == "") {
			return g[0] // code: Token::parse, token == ""
		}
		if strings.HasSuffix(g[2], "=") && strings.ContainsAny(g[2][:1], "_-") && smallRe().MatchString(value) {
			return g[0] // a count: TOKEN_LENGTH=64
		}
		if countRe().MatchString(g[2]) && digitsRe().MatchString(value) {
			return g[0] // max_token_count=4096
		}
		if g[3] == "" {
			return g[1] + g[2] + quote + mark("<secret>")
		}
		return g[1] + g[2] + quote + mark("<secret>") + quote
	})
	s = longRe().ReplaceAllStringFunc(s, func(m string) string {
		if secretLike(m) {
			return mark("<secret>")
		}
		return m
	})
	s = base64Re().ReplaceAllStringFunc(s, func(m string) string {
		if secretLike(m) && strings.ToLower(m) != m && strings.ToUpper(m) != m && !shortParts(m) {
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
		s = replaceGroups(re, s, func(g []string) string {
			return mangledTail(g[1], mark) + g[2]
		})
	}
	s = homesRe().ReplaceAllStringFunc(s, func(m string) string {
		if m == "/users/me" {
			return m // YouTrack's API: /api/users/me
		}
		return "~"
	})
	s = replaceGroups(mangledRe(), s, func(g []string) string {
		return g[1] + mangledTail(g[2], mark)
	})
	s = gluedHomeRe().ReplaceAllStringFunc(s, func(m string) string { return m[:1] + "~-" + mark("<path>") })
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
	s = replaceGroups(ipv6Re(), s, func(g []string) string {
		if inCode(g[1], g[2], g[3]) {
			return g[0]
		}
		return g[1] + ip(g[2]) + g[3]
	})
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
			core := regexp.QuoteMeta(short) + `(?:\.[A-Za-z0-9-]*[A-Za-z0-9])*`
			s = replaceBetween(s, "(?i)", core, mark("<machine>"))
			s = replaceGlued(s, "(?i)"+core, mark("<machine>"), false)
		}
		s = replaceWord(s, sc.Machine, mark("<machine>"))
	}
	s = scrubBareHosts(s, mark)
	projects := slices.Clone(sc.Projects)
	known := func(key string) bool {
		return slices.ContainsFunc(projects, func(p string) bool { return strings.EqualFold(p, key) })
	}
	s = replaceGroups(issueIDRe(), s, func(g []string) string {
		key := g[1]
		if notIssue[strings.ToLower(key)] && !known(key) {
			return g[0]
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
		case len(p) == 2 && shortWords[strings.ToLower(p)]:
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

// shortParts reports whether slashes split s into the short names of a path,
// which an encoded key hardly ever has.
func shortParts(s string) bool {
	return !slices.ContainsFunc(strings.Split(s, "/"), func(part string) bool { return len(part) >= 20 })
}

// scrubKeys replaces keys and certificates, from BEGIN to END, or as far as
// the encoded lines go when one was cut off.
func scrubKeys(s string, mark func(string) string) string {
	var b strings.Builder
	at, ends := 0, true
	for {
		start := pemRe().FindStringIndex(s[at:])
		if start == nil {
			return b.String() + s[at:]
		}
		end := at + start[1]
		if ends {
			// Asked only until there is none: a text may have many starts.
			if loc := pemEndRe().FindStringIndex(s[at+start[0]:]); loc != nil {
				end = at + start[0] + loc[1]
			} else {
				ends = false
			}
		}
		b.WriteString(s[at:at+start[0]] + mark("<secret>"))
		at = end
	}
}

// scrubPhrases replaces the secrets of headers, command lines and sentences,
// where no = or : right before one tells it.
func scrubPhrases(s string, mark func(string) string) string {
	digit := func(v string) bool { return strings.ContainsAny(v, "0123456789") }
	plain := func(v string) bool {
		w := strings.ToLower(strings.TrimRight(v, ".,;:!?)"))
		return notSecret[w] || proseWords[w]
	}
	s = replaceGroups(authRe(), s, func(g []string) string {
		if plain(g[3]) || g[2] == "" && !digit(g[3]) && len(g[3]) < 16 {
			return g[0] // "authorization: the request …"
		}
		return g[1] + g[2] + mark("<token>")
	})
	s = replaceGroups(sessionRe(), s, func(g []string) string {
		if plain(g[2]) {
			return g[0]
		}
		return g[1] + mark("<secret>")
	})
	s = replaceGroups(loginRe(), s, func(g []string) string {
		if digitsRe().MatchString(g[4] + g[5]) {
			return g[0] // docker run -u 1000:1000
		}
		return g[1] + g[2] + g[3] + mark("<user>") + ":" + mark("<secret>")
	})
	s = replaceGroups(flagRe(), s, func(g []string) string {
		if plain(g[2]) || strings.HasPrefix(strings.ToLower(g[1]), "--with-token") {
			return g[0]
		}
		return g[1] + mark("<secret>")
	})
	s = replaceGroups(saidRe(), s, func(g []string) string {
		if !digit(g[2]) || !hasLetter(g[2]) || encodingRe().MatchString(g[2]) {
			return g[0]
		}
		return g[1] + mark("<secret>")
	})
	return replaceGroups(netrcRe(), s, func(g []string) string {
		if !digit(g[4]) {
			return g[0]
		}
		return g[1] + mark("<user>") + g[3] + mark("<secret>")
	})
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
		s = replaceGlued(s, "(?i)"+strings.Join(quoted, `[-_. ]?`), mark("<path>"), true)
	}
	return s
}

// inCode reports whether what looks like an IPv6 address is part of a path in
// code: the d::f of std::fs, between the letters before and after.
func inCode(before, s, after string) bool {
	return before != "" && (!strings.HasPrefix(s, ":") || strings.HasPrefix(s, "::")) ||
		after != "" && !strings.HasSuffix(s, ":") || !strings.ContainsAny(s, "0123456789")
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

// replaceGroups replaces every match of re in s by what with makes of its
// groups, the whole match first. Matching the found text again on its own
// would not do: \b and the like need the text around it.
func replaceGroups(re *regexp.Regexp, s string, with func(g []string) string) string {
	var b strings.Builder
	at := 0
	for _, loc := range re.FindAllStringSubmatchIndex(s, -1) {
		g := make([]string, len(loc)/2)
		for i := range g {
			if loc[2*i] >= 0 {
				g[i] = s[loc[2*i]:loc[2*i+1]]
			}
		}
		b.WriteString(s[at:loc[0]] + with(g))
		at = loc[1]
	}
	return b.String() + s[at:]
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
// or next to a letter outside ASCII (see replaceGlued).
func replaceWord(s, old, repl string) string { return replaceWordRe(s, "(?i)", old, repl) }

// replaceWordCase is replaceWord in old's case only: project short names
// are upper case, and a lower-case word like "ri" is not one.
func replaceWordCase(s, old, repl string) string { return replaceWordRe(s, "", old, repl) }

func replaceWordRe(s, flags, old, repl string) string {
	s = replaceBetween(s, flags, regexp.QuoteMeta(old), repl)
	return replaceGlued(s, flags+regexp.QuoteMeta(old), repl, false)
}

// replaceGlued replaces the pattern core in s where it stands next to a
// letter outside ASCII that is likely another word's: the writing has no case
// (的Kim), the case changes there (éKim), or the name has six characters or
// more. A short one in the same case stays: Ana ends "mañana". under is
// whether _ separates words too.
func replaceGlued(s, core, repl string, under bool) string {
	re := regexp.MustCompile(core)
	var b strings.Builder
	kept := 0
	for at := 0; at < len(s); {
		m := re.FindStringIndex(s[at:])
		if m == nil {
			break
		}
		start, end := at+m[0], at+m[1]
		if !standsAlone(s, start, end, under) {
			_, n := utf8.DecodeRuneInString(s[start:])
			at = start + n
			continue
		}
		b.WriteString(s[kept:start] + repl)
		at, kept = end, end
	}
	return b.String() + s[kept:]
}

// standsAlone reports whether no word goes on across either end of
// s[start:end].
func standsAlone(s string, start, end int, under bool) bool {
	name := []rune(s[start:end])
	long, first, last := len(name) >= 6, name[0], name[len(name)-1]
	second := name[min(1, len(name)-1)]
	open := func(r rune) bool {
		return r != '_' && !unicode.IsLetter(r) && !unicode.IsDigit(r) || r == '_' && under
	}
	if start > 0 {
		r, _ := utf8.DecodeLastRuneInString(s[:start])
		if r < utf8.RuneSelf && !open(r) {
			return false
		}
		if r >= utf8.RuneSelf && !long && cased(r) && cased(first) &&
			(!unicode.IsUpper(first) || !unicode.IsLower(r) && !unicode.IsLower(second)) {
			return false
		}
	}
	if end < len(s) {
		r, _ := utf8.DecodeRuneInString(s[end:])
		if r < utf8.RuneSelf && !open(r) {
			return false
		}
		if r >= utf8.RuneSelf && !long && cased(r) && cased(last) && unicode.IsLower(last) == unicode.IsLower(r) {
			return false
		}
	}
	return true
}

func cased(r rune) bool { return unicode.IsUpper(r) || unicode.IsLower(r) }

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
