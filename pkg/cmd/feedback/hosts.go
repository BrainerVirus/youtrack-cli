package feedback

import (
	"regexp"
	"slices"
	"strings"
	"unicode"
)

// A bare host name looks like a file (main.rs), a jq path (.issue.name) or a
// Go name (os.Args). So a name goes only when it is likely a server's:
//   - it ends in an internal top level (.internal, .corp, .local, .example)
//     or in one no program uses for files or fields (.com, .org, .cl)
//   - it has three labels or more and ends in another country's or common one
//   - it has a port, and does not end in a file extension (main.rs:42)
//   - it follows a word such as host, server or "dial tcp"
//
// Public sites that ytrack, Go and Rust refer to stay.
var (
	// bareHostRe matches words that announce a host, a dot or *. in front, the
	// name, its port and a parenthesis after it. A label may hold a mark.
	bareHostRe = lazyRegexp(`((?:(?i:\b(?:host|hostname|server|proxy|domain|lookup|dial (?:tcp|udp)[46]?))(?:["']?[ \t]*[:=][ \t]*|[ \t]+)["'` + "`" + `]?)*)` +
		`(\*?\.?)((?:[\p{L}\p{N}_]|\x00[0-9]+\x00)(?:[\p{L}\p{N}_-]|\x00[0-9]+\x00)*(?:\.(?:[\p{L}\p{N}_-]|\x00[0-9]+\x00)+)*)(:[0-9]{1,5}\b)?((?:\(\)?)?)`)
	lookupRe    = lazyRegexp(`(?i)dial (?:tcp|udp)[46]?: lookup $`)
	hostValueRe = lazyRegexp(`(?i)(?:host|hostname|server)["']?(?:=|[ \t]*=[ \t]*["'` + "`" + `])$`)
)

// surelyHosts end the names of servers and hardly anything else.
var surelyHosts = wordSet(`internal corp lan intranet localdomain local example
	com net org edu gov mil biz cloud
	cl mx uk de fr nl br eu es co`)

// codeWords are those of them that are also names in code.
var codeWords = wordSet(`local example internal`)

// maybeHosts end server names of three labels or more: shorter ones may be
// code or files.
var maybeHosts = wordSet(`io dev app tech site online group systems solutions network
	ar pe ec uy bo ve cr us ca au nz jp cn kr tr za ch at be ie pt cz dk se fi it hu ro gr il ai me
	ru ua kz th vn sg hk tw ph ae ng ke eg lv ee sk si bg hr lu gt hn sv pa`)

// fileExts end file names, which may have a line number after them.
var fileExts = wordSet(`go rs py js ts tsx jsx mjs cjs json jsonl yml yaml toml md txt log sh bash zsh fish
	ps1 bat cmd exe dll so html htm css scss sql c h cc cpp hpp cs java kt kts rb php pl lua swift vue svelte
	lock mod sum work xml csv tsv tmpl golden conf cfg ini env svg png jpg gif pdf zip tar gz bz xz zst rpm deb
	dmg msi pkg apk iso pem crt key pub sig sock pid bak old orig tmp out test mk in am ac diff patch`)

// extHosts are those of them that are also countries' domains: with a word such
// as host in front and three labels, or after "dial tcp: lookup", it is a server.
var extHosts = wordSet(`in sh ac am rs py md pl mk ps cc so`)

// templates end files that have .example or .local after that.
var templates = wordSet(`go rs py js ts json yml yaml toml conf cfg ini env xml md txt sh`)

// dottedHosts end a name with a dot in front that is a domain and its hosts
// (.acme.com), not a jq path (.repo.org).
var dottedHosts = wordSet(`com net corp lan intranet internal cloud cl mx uk fr nl br eu`)

// localNames are files and folders that end in .local.
var localNames = wordSet(`settings config env makefile gitconfig zshrc bashrc`)

// notHosts are words that follow "host=" or "server " and name no server.
var notHosts = wordSet(`localhost default not no unknown error status line port code exit http https key name
	url get post put patch delete head options true false null nil none empty unset missing invalid expired required`)

// publicHosts are sites about ytrack, its code and the tools it is built
// with; the names below them stay too.
var publicHosts = strings.Fields(`github.com githubusercontent.com githubassets.com brainervirus.github.io ghcr.io
	jetbrains.com golang.org go.dev gopkg.in go.uber.org go.yaml.in go.opentelemetry.io go-simpler.org modernc.org
	mvdan.cc honnef.co charm.land filippo.io k8s.io 4d63.com codeberg.org docs.rs crates.io rust-lang.org rustup.rs
	sigstore.dev npmjs.com npmjs.org nodejs.org python.org pypi.org brew.sh scoop.sh skills.sh vnd.dev w3.org
	json-schema.org spec.openapis.org shields.io stackoverflow.com wikipedia.org mozilla.org microsoft.com apple.com
	debian.org ubuntu.com freedesktop.org kernel.org letsencrypt.org conventionalcommits.org keepachangelog.com
	semver.org asp.net socket.io`)

// cloudApexes are YouTrack Cloud's own domains; the names below them are not
// public.
var cloudApexes = wordSet(`youtrack.cloud myjetbrains.com`)

func wordSet(words string) map[string]bool {
	set := map[string]bool{}
	for _, w := range strings.Fields(words) {
		set[w] = true
	}
	return set
}

// scrubBareHosts replaces the names of servers ytrack was not told about,
// and the path that follows one.
func scrubBareHosts(s string, mark func(string) string) string {
	host, path := mark("<host>"), mark("<path>")
	s = replaceGroups(bareHostRe(), s, func(g []string) string {
		if g[2] == "." && !dottedHosts[g[3][strings.LastIndex(g[3], ".")+1:]] || !namesServer(g[1], strings.TrimRight(g[3], "-"), g[4] != "", g[5]) {
			return g[0]
		}
		return g[1] + g[2] + host + g[4] + g[5]
	})
	// A path, also as git writes it: host:team/app.git.
	tail := regexp.MustCompile(host + "(:[0-9]+)?(/|:[A-Za-z0-9._~-]*/)([^\\s\"'<>()\\[\\]{}`,;]+)")
	return replaceGroups(tail, s, func(g []string) string {
		rest := strings.TrimRight(g[3], ".:")
		if rest == "" {
			return g[0]
		}
		return host + g[1] + g[2][:1] + path + g[3][len(rest):]
	})
}

// namesServer reports whether name, found after the words before, is likely
// a server's name; call is the parenthesis after it, both when nothing is
// between them.
func namesServer(before, name string, port bool, call string) bool {
	low := strings.ToLower(name)
	labels := strings.Split(low, ".")
	last := labels[len(labels)-1]
	if low == "localhost" || last == "" || strings.IndexFunc(name, unicode.IsLetter) < 0 && !strings.Contains(name, "\x00") {
		return false
	}
	if cloudApexes[low] || slices.ContainsFunc(publicHosts, func(h string) bool {
		return low == h || strings.HasSuffix(low, "."+h)
	}) {
		return false
	}
	if len(labels) == 1 {
		if notHosts[low] || strings.Contains(name, "\x00") || strings.IndexFunc(name, unicode.IsLetter) < 0 {
			return false
		}
		return call == "" && (lookupRe().MatchString(before) || before != "" && port || hostValueRe().MatchString(before))
	}
	// os.Args, u.Host and now.local() are names in code.
	written := name[strings.LastIndex(name, ".")+1:]
	oneCase := written == last || written == strings.ToUpper(last)
	if labels[0] == "self" || codeWords[last] && (call == "()" || !oneCase) {
		return false
	}
	// config.yml.example and settings.local are files.
	if templates[labels[len(labels)-2]] && !port || last == "local" && localNames[labels[0]] {
		return false
	}
	if surelyHosts[last] {
		return true
	}
	if maybeHosts[last] && len(labels) > 2 && call == "" {
		return true
	}
	if extHosts[last] && oneCase && call == "" && (before != "" && len(labels) > 2 || lookupRe().MatchString(before)) {
		return true
	}
	first := []rune(last)[0]
	return (port || before != "") && call == "" && oneCase && !fileExts[last] && !notHosts[last] && len(last) > 1 &&
		(unicode.IsLetter(first) || first == 0)
}
