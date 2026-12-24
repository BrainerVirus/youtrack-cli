//! Names of servers ytrack was not told about.
//!
//! A bare host name looks like a file (main.rs), a jq path (.issue.name) or a name in code
//! (os.Args). So a name goes only when it is likely a server's:
//! - it ends in an internal top level (.internal, .corp, .local, .example) or in one no program uses
//!   for files or fields (.com, .org, .cl)
//! - it has three labels or more and ends in another country's or common one
//! - it has a port, and does not end in a file extension (main.rs:42)
//! - it follows a word such as host, server or "dial tcp"
//!
//! Public sites that ytrack, Go and Rust refer to stay.

use super::{Marks, Text, listed, replace};
use crate::fold::lower;
use crate::unicode::letter;

/// Words that announce a host, a dot or *. in front, the name, its port and a parenthesis after it. A
/// label may hold a mark.
const BARE: &str = concat!(
    r#"((?:(?i:\b(?:host|hostname|server|proxy|domain|lookup|dial (?:tcp|udp)[46]?))(?:["']?[ \t]*[:=][ \t]*|[ \t]+)["'`]?)*)"#,
    r"(\*?\.?)((?:[\p{L}\p{N}_]|\x00[0-9]+\x00)(?:[\p{L}\p{N}_-]|\x00[0-9]+\x00)*(?:\.(?:[\p{L}\p{N}_-]|\x00[0-9]+\x00)+)*)(:[0-9]{1,5}\b)?((?:\(\)?)?)"
);
const LOOKUP: &str = r"(?i)dial (?:tcp|udp)[46]?: lookup $";
const VALUE: &str = r#"(?i)(?:host|hostname|server)["']?(?:=|[ \t]*=[ \t]*["'`])$"#;

/// They end the names of servers and hardly anything else.
const SURELY: &str = "\
    internal corp lan intranet localdomain local example \
    com net org edu gov mil biz cloud \
    cl mx uk de fr nl br eu es co";

/// Those of them that are also names in code.
const CODE: &str = "local example internal";

/// They end server names of three labels or more: shorter ones may be code or files.
const MAYBE: &str = "\
    io dev app tech site online group systems solutions network \
    ar pe ec uy bo ve cr us ca au nz jp cn kr tr za ch at be ie pt cz dk se fi it hu ro gr il ai me \
    ru ua kz th vn sg hk tw ph ae ng ke eg lv ee sk si bg hr lu gt hn sv pa";

/// They end file names, which may have a line number after them.
const EXTENSIONS: &str = "\
    go rs py js ts tsx jsx mjs cjs json jsonl yml yaml toml md txt log sh bash zsh fish \
    ps1 bat cmd exe dll so html htm css scss sql c h cc cpp hpp cs java kt kts rb php pl lua swift vue svelte \
    lock mod sum work xml csv tsv tmpl golden conf cfg ini env svg png jpg gif pdf zip tar gz bz xz zst rpm deb \
    dmg msi pkg apk iso pem crt key pub sig sock pid bak old orig tmp out test mk in am ac diff patch";

/// Those of them that are also countries' domains: with a word such as host in front and three
/// labels, or after "dial tcp: lookup", it is a server.
const BOTH: &str = "in sh ac am rs py md pl mk ps cc so";

/// They end files that have .example or .local after that.
const TEMPLATES: &str = "go rs py js ts json yml yaml toml conf cfg ini env xml md txt sh";

/// They end a name with a dot in front that is a domain and its hosts (.acme.com), not a jq path
/// (.repo.org).
const DOTTED: &str = "com net corp lan intranet internal cloud cl mx uk fr nl br eu";

/// Files and folders that end in .local.
const LOCAL: &str = "settings config env makefile gitconfig zshrc bashrc";

/// Words that follow "host=" or "server " and name no server.
const NOT_HOSTS: &str = "\
    localhost default not no unknown error status line port code exit http https key name \
    url get post put patch delete head options true false null nil none empty unset missing invalid expired required";

/// Sites about ytrack, its code and the tools it is built with; the names below them stay too.
const PUBLIC: &str = "\
    github.com githubusercontent.com githubassets.com brainervirus.github.io ghcr.io \
    jetbrains.com golang.org go.dev gopkg.in go.uber.org go.yaml.in go.opentelemetry.io go-simpler.org modernc.org \
    mvdan.cc honnef.co charm.land filippo.io k8s.io 4d63.com codeberg.org docs.rs crates.io rust-lang.org rustup.rs \
    sigstore.dev npmjs.com npmjs.org nodejs.org python.org pypi.org brew.sh scoop.sh skills.sh vnd.dev w3.org \
    json-schema.org spec.openapis.org shields.io stackoverflow.com wikipedia.org mozilla.org microsoft.com apple.com \
    debian.org ubuntu.com freedesktop.org kernel.org letsencrypt.org conventionalcommits.org keepachangelog.com \
    semver.org asp.net socket.io";

/// YouTrack Cloud's own domains; the names below them are not public.
const CLOUD_APEXES: &str = "youtrack.cloud myjetbrains.com";

/// Replaces them, and the path that follows one.
pub fn scrub_hosts(t: &mut Text, marks: &mut Marks) {
    let (host, path) = (marks.add("<host>"), marks.add("<path>"));
    replace(t, BARE, |m| {
        let (before, dot, name) = (m.get(1), m.get(2), m.get(3));
        let (port, call) = (m.get(4), m.get(5));
        let found = Found {
            before: &before,
            name: name.trim_end_matches('-'),
            port: !port.is_empty(),
            call: &call,
        };
        let last = name.rsplit('.').next().unwrap_or_default();
        if dot == "." && !listed(DOTTED, last) || !found.is_server() {
            return m.get(0);
        }
        before + &dot + &host + &port + &call
    });
    // A path, also as git writes it: host:team/app.git.
    let tail = format!(r#"{host}(:[0-9]+)?(/|:[A-Za-z0-9._~-]*/)([^\s"'<>()\[\]{{}}`,;]+)"#);
    replace(t, &tail, |m| {
        let whole = m.get(3);
        let rest = whole.trim_end_matches(['.', ':']);
        if rest.is_empty() {
            return m.get(0);
        }
        let end = &whole[rest.len()..];
        format!("{host}{}{}{path}{end}", m.get(1), &m.get(2)[..1])
    });
}

struct Found<'a> {
    /// The words before it that announce a host.
    before: &'a str,
    name: &'a str,
    port: bool,
    /// The parenthesis that follows it, both when nothing is between them.
    call: &'a str,
}

impl Found<'_> {
    fn announced(&self, pattern: &str) -> bool {
        let before: Text = self.before.chars().collect();
        super::Regex::new(pattern).is_ok_and(|re| re.find(&before, 0).is_some())
    }

    /// Whether it is likely a server's name.
    fn is_server(&self) -> bool {
        let low = lower(self.name);
        let labels: Vec<&str> = low.split('.').collect();
        let last = labels[labels.len() - 1];
        let marked = self.name.contains('\0');
        if low == "localhost" || last.is_empty() || !self.name.contains(letter) && !marked {
            return false;
        }
        let public = |h: &str| {
            low.strip_suffix(h)
                .is_some_and(|b| b.is_empty() || b.ends_with('.'))
        };
        if listed(CLOUD_APEXES, &low) || PUBLIC.split_whitespace().any(public) {
            return false;
        }
        let announced = !self.before.is_empty();
        if labels.len() == 1 {
            if marked || !self.call.is_empty() || listed(NOT_HOSTS, &low) {
                return false;
            }
            return self.announced(LOOKUP) || announced && self.port || self.announced(VALUE);
        }
        // os.Args, u.Host and now.local() are names in code.
        let written = self.name.rsplit('.').next().unwrap_or_default();
        let one_case = written == last || written == last.to_uppercase();
        if labels[0] == "self" || listed(CODE, last) && (self.call == "()" || !one_case) {
            return false;
        }
        // config.yml.example and settings.local are files.
        let file = listed(TEMPLATES, labels[labels.len() - 2]) && !self.port;
        if file || last == "local" && listed(LOCAL, labels[0]) {
            return false;
        }
        if listed(SURELY, last) || listed(MAYBE, last) && labels.len() > 2 && self.call.is_empty() {
            return true;
        }
        if listed(BOTH, last)
            && one_case
            && self.call.is_empty()
            && (announced && labels.len() > 2 || self.announced(LOOKUP))
        {
            return true;
        }
        let word = last.starts_with(|c| letter(c) || c == '\0');
        (self.port || announced)
            && self.call.is_empty()
            && one_case
            && !listed(EXTENSIONS, last)
            && !listed(NOT_HOSTS, last)
            && last.len() > 1
            && word
    }
}
