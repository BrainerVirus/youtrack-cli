//! Reads certificates as strictly as Go's crypto/x509, which refuses a chain with one it cannot
//! parse and leaves such a certificate out of the trust store.

use std::net::IpAddr;
use std::time::Duration;

use rustls::pki_types::{self, ServerName, UnixTime};

use super::Url;

const BOOLEAN: u8 = 0x01;
const INTEGER: u8 = 0x02;
const BITS: u8 = 0x03;
const OCTETS: u8 = 0x04;
const OID: u8 = 0x06;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;

/// The rest of some DER, read from its start like Go's cryptobyte.String.
#[derive(Clone, Copy)]
struct Der<'a>(&'a [u8]);

impl<'a> Der<'a> {
    /// The next element: its tag, its content and all of it.
    fn any(&mut self) -> Option<(u8, Der<'a>, &'a [u8])> {
        let b = self.0;
        let (tag, first) = (*b.first()?, usize::from(*b.get(1)?));
        if tag & 0x1F == 0x1F {
            return None;
        }
        let (start, len) = if first < 0x80 {
            (2, first)
        } else {
            let size = first & 0x7F;
            let bytes = b.get(2..2 + size).filter(|_| (1..=4).contains(&size))?;
            let len = bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b));
            // DER has only the shortest form.
            if len < 0x80 || bytes[0] == 0 {
                return None;
            }
            (2 + size, len)
        };
        let end = start.checked_add(len)?;
        let content = b.get(start..end)?;
        self.0 = &b[end..];
        Some((tag, Der(content), &b[..end]))
    }

    fn next_is(&self, tag: u8) -> bool {
        self.0.first() == Some(&tag)
    }

    fn take(&mut self, tag: u8) -> Option<Der<'a>> {
        self.any().filter(|(t, ..)| *t == tag).map(|(_, c, _)| c)
    }

    /// An element with its tag and length.
    fn whole(&mut self, tag: u8) -> Option<&'a [u8]> {
        self.any().filter(|(t, ..)| *t == tag).map(|(.., all)| all)
    }

    /// `Some(None)` when the next element has another tag.
    fn optional(&mut self, tag: u8) -> Option<Option<Der<'a>>> {
        if self.next_is(tag) {
            self.take(tag).map(Some)
        } else {
            Some(None)
        }
    }

    fn integer(&mut self, tag: u8) -> Option<&'a [u8]> {
        let b = self.take(tag)?.0;
        let padded =
            matches!(b, [0, n, ..] if n & 0x80 == 0) || matches!(b, [0xFF, n, ..] if n & 0x80 != 0);
        (!b.is_empty() && !padded).then_some(b)
    }

    /// An integer from 0 to `i64::MAX`.
    fn count(&mut self, tag: u8) -> Option<u64> {
        let b = self.integer(tag)?;
        let fits = b.len() <= 8 && b[0] & 0x80 == 0;
        fits.then(|| b.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
    }

    fn boolean(&mut self) -> Option<bool> {
        match self.take(BOOLEAN)?.0 {
            [0] => Some(false),
            [0xFF] => Some(true),
            _ => None,
        }
    }

    /// Bits that are whole bytes, as keys and signatures are. Go shifts others, which spoils them.
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let whole = matches!(
            self.0,
            [3, _, 0, ..] | [3, 0x81, _, 0, ..] | [3, 0x82, _, _, 0, ..]
        );
        self.bits().filter(|_| whole)
    }

    /// The bytes of a bit string. Its unused bits are zero.
    fn bits(&mut self) -> Option<&'a [u8]> {
        let (unused, bytes) = self.take(BITS)?.0.split_first()?;
        let last = bytes.last().copied().unwrap_or(0);
        let good = *unused <= 7
            && !(bytes.is_empty() && *unused != 0)
            && last & ((1u8 << unused) - 1) == 0;
        good.then_some(bytes)
    }

    /// An object identifier whose numbers fit in 31 bits.
    fn oid(&mut self) -> Option<&'a [u8]> {
        let b = self.take(OID)?.0;
        let (mut n, mut size) = (0u32, 0);
        for byte in b {
            if size == 5 || n >= 1 << 24 || (size == 0 && *byte == 0x80) {
                return None;
            }
            n = n << 7 | u32::from(byte & 0x7F);
            size += 1;
            if byte & 0x80 == 0 {
                (n, size) = (0, 0);
            }
        }
        (!b.is_empty() && size == 0).then_some(b)
    }

    /// A time in the only forms RFC 5280 allows. Go also reads some that no other library does.
    fn time(&mut self) -> Option<UnixTime> {
        let (tag, text, _) = self.any()?;
        let digits = text.0.strip_suffix(b"Z")?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let n = |b: &[u8]| b.iter().fold(0, |n, d| n * 10 + i64::from(d - b'0'));
        let (year, rest) = match (tag, digits.len()) {
            (0x17, 12) => {
                let year = n(&digits[..2]);
                (year + if year < 50 { 2000 } else { 1900 }, &digits[2..])
            }
            (0x18, 14) => (n(&digits[..4]), &digits[4..]),
            _ => return None,
        };
        let part = |i: usize| n(&rest[2 * i..2 * i + 2]);
        let (month, day) = (part(0), part(1));
        let first = |month| crate::jq::days(year, month, 1);
        let length = match month {
            1..=11 => first(month + 1) - first(month),
            12 => 31,
            _ => return None,
        };
        if !(1..=length).contains(&day) || part(2) > 23 || part(3) > 59 || part(4) > 59 {
            return None;
        }
        let secs =
            crate::jq::days(year, month, day) * 86_400 + part(2) * 3600 + part(3) * 60 + part(4);
        let secs = u64::try_from(secs).unwrap_or(0);
        Some(UnixTime::since_unix_epoch(Duration::from_secs(secs)))
    }

    /// Reads elements of one tag until the end.
    fn each(mut self, tag: u8, mut read: impl FnMut(Der<'a>) -> Option<()>) -> Option<()> {
        while !self.0.is_empty() {
            read(self.take(tag)?)?;
        }
        Some(())
    }
}

/// The alternative names of a certificate, or the names that a constraint lists.
#[derive(Default)]
struct Names<'a> {
    dns: Vec<&'a str>,
    emails: Vec<&'a str>,
    /// Of an alternative name, only the host.
    uris: Vec<String>,
    /// Of a constraint, an address and then its mask.
    ips: Vec<&'a [u8]>,
}

/// The parts of a certificate that decide about a chain, as slices of its DER.
pub struct Certificate<'a> {
    pub raw: &'a [u8],
    /// The part that is signed.
    pub signed: &'a [u8],
    pub algorithm: &'a [u8],
    pub signature: &'a [u8],
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    /// The public key with its algorithm.
    pub key_info: &'a [u8],
    pub key_algorithm: &'a [u8],
    pub key: &'a [u8],
    pub from: UnixTime,
    pub to: UnixTime,
    version: u64,
    /// Basic constraints, if it has them: whether it is a CA, and how many others may follow it.
    basic: Option<(bool, Option<u64>)>,
    /// Its key usage, if it names any, includes signing certificates.
    may_sign: bool,
    /// Its extended key usage, if it names any, includes TLS servers.
    pub for_servers: bool,
    /// It has a critical extension that nothing here knows.
    pub unhandled: bool,
    /// It asks for a policy, or maps one to any policy, which is not followed here.
    pub policy: bool,
    /// It has something that is checked here and that rustls refuses because it does not know it.
    pub beyond_rustls: bool,
    alternative: Option<&'a [u8]>,
    names: Names<'a>,
    /// The names below it: those permitted and those excluded.
    limits: Option<(Names<'a>, Names<'a>)>,
    key_id: &'a [u8],
    issuer_key_id: &'a [u8],
}

impl<'a> Certificate<'a> {
    /// None for a certificate that Go cannot parse.
    pub fn read(raw: &'a [u8]) -> Option<Certificate<'a>> {
        let mut outside = Der(raw);
        let mut whole = outside.take(SEQUENCE)?;
        if !outside.0.is_empty() {
            return None;
        }
        let signed = whole.whole(SEQUENCE)?;
        let algorithm = whole.take(SEQUENCE)?;
        let signature = whole.bytes()?;
        let mut rest = Der(signed).take(SEQUENCE)?;
        let version = match rest.optional(0xA0)? {
            Some(mut v) => v.count(INTEGER).filter(|n| *n <= 2 && v.0.is_empty())? + 1,
            None => 1,
        };
        // Not negative.
        rest.integer(INTEGER).filter(|b| b[0] & 0x80 == 0)?;
        if rest.take(SEQUENCE)?.0 != algorithm.0 {
            return None;
        }
        algorithm_parts(algorithm)?;
        let issuer = rest.whole(SEQUENCE)?;
        let mut validity = rest.take(SEQUENCE)?;
        let subject = rest.whole(SEQUENCE)?;
        check_name(issuer)?;
        check_name(subject)?;
        let key_info = rest.whole(SEQUENCE)?;
        let mut parts = Der(key_info).take(SEQUENCE)?;
        let key_algorithm = parts.take(SEQUENCE)?;
        let key = parts.bytes()?;
        check_key(key_algorithm, key)?;
        let mut out = Certificate {
            raw,
            signed,
            algorithm: algorithm.0,
            signature,
            issuer,
            subject,
            key_info,
            key_algorithm: key_algorithm.0,
            key,
            from: validity.time()?,
            to: validity.time()?,
            version,
            basic: None,
            may_sign: true,
            for_servers: true,
            unhandled: false,
            policy: false,
            beyond_rustls: false,
            alternative: None,
            names: Names::default(),
            limits: None,
            key_id: &[],
            issuer_key_id: &[],
        };
        if version > 1 {
            rest.optional(0x81)?;
            rest.optional(0x82)?;
        }
        if version == 3
            && let Some(mut extensions) = rest.optional(0xA3)?
        {
            let mut seen = vec![];
            extensions.take(SEQUENCE)?.each(SEQUENCE, |mut e| {
                let id = e.oid()?;
                let critical = e.next_is(BOOLEAN) && e.boolean()?;
                let value = e.take(OCTETS)?;
                if seen.contains(&id) {
                    return None;
                }
                seen.push(id);
                let known = out.extension(id, critical, value)?;
                out.unhandled |= critical && !known;
                Some(())
            })?;
        }
        Some(out)
    }

    /// Reads an extension; false when it is not known, None when it is malformed.
    fn extension(&mut self, id: &[u8], critical: bool, mut value: Der<'a>) -> Option<bool> {
        let kind = match id {
            [0x55, 0x1D, kind] => *kind,
            // Authority information access.
            [0x2B, 6, 1, 5, 5, 7, 1, 1] => {
                return (!critical && check_access(value).is_some()).then_some(true);
            }
            _ => return Some(false),
        };
        // Policies, their mappings and constraints. RFC 5280 wants some of them to be critical.
        self.beyond_rustls |= critical && matches!(kind, 32 | 33 | 36 | 54);
        match kind {
            // The key's own ID.
            14 if !critical => self.key_id = value.take(OCTETS)?.0,
            // Key usage: the sixth bit is for signing certificates. No bit at all is no usage.
            15 => {
                let bits = value.bits()?;
                let used = |i: usize, mask: u8| bits.get(i).is_some_and(|b| b & mask != 0);
                self.may_sign = used(0, 0x04) || !(used(0, 0xFF) || used(1, 0x80));
            }
            17 => {
                self.alternative = Some(value.0);
                self.names = alternative_names(value)?;
                let n = &self.names;
                return Some(
                    !(n.dns.is_empty()
                        && n.emails.is_empty()
                        && n.uris.is_empty()
                        && n.ips.is_empty()),
                );
            }
            19 => {
                let mut parts = value.take(SEQUENCE)?;
                let ca = parts.next_is(BOOLEAN) && parts.boolean()?;
                let below = parts.next_is(INTEGER).then(|| parts.count(INTEGER));
                self.basic = Some((ca, if let Some(n) = below { Some(n?) } else { None }));
            }
            30 => {
                let mut parts = value.take(SEQUENCE)?;
                let (permitted, excluded) = (parts.optional(0xA0)?, parts.optional(0xA1)?);
                let empty = [permitted, excluded]
                    .iter()
                    .all(|p| p.is_none_or(|p| p.0.is_empty()));
                if empty || !parts.0.is_empty() || !value.0.is_empty() {
                    return None;
                }
                let mut known = true;
                let mut read = |p: Option<Der<'a>>| match p {
                    Some(p) => constraint_names(p, &mut known),
                    None => Some(Names::default()),
                };
                let limits = (read(permitted)?, read(excluded)?);
                let only_known = |n: &Names| n.emails.is_empty() && n.uris.is_empty();
                self.beyond_rustls |= !(known && only_known(&limits.0) && only_known(&limits.1));
                self.limits = Some(limits);
                return Some(known);
            }
            31 => check_revocation_points(value)?,
            // Policies, none of them twice.
            32 => {
                let mut seen = vec![];
                value.take(SEQUENCE)?.each(SEQUENCE, |mut p| {
                    let id = p.take(OID)?.0;
                    if !policy_id(id) || seen.contains(&id) {
                        return None;
                    }
                    seen.push(id);
                    Some(())
                })?;
            }
            // Policy mappings.
            33 => value.take(SEQUENCE)?.each(SEQUENCE, |mut pair| {
                const ANY: &[u8] = &[0x55, 0x1D, 0x20, 0];
                let (from, to) = (pair.take(OID)?.0, pair.take(OID)?.0);
                self.policy |= from == ANY || to == ANY;
                Some(())
            })?,
            // The ID of the issuer's key.
            35 if !critical => {
                if let Some(id) = value.take(SEQUENCE)?.optional(0x80)? {
                    self.issuer_key_id = id.0;
                }
            }
            // Policy constraints: whether some policy is required.
            36 => {
                let mut parts = value.take(SEQUENCE)?;
                if parts.next_is(0x80) {
                    parts.integer(0x80).filter(|b| b.len() <= 8)?;
                    self.policy = true;
                }
                if parts.next_is(0x81) {
                    parts.integer(0x81).filter(|b| b.len() <= 8)?;
                }
            }
            // Extended key usage: a list of purposes. An empty one is no limit.
            37 => {
                let mut purposes = value.take(SEQUENCE)?;
                let (mut servers, mut any) = (purposes.0.is_empty(), false);
                while !purposes.0.is_empty() {
                    let purpose = purposes.oid()?;
                    servers |= purpose == [0x2B, 6, 1, 5, 5, 7, 3, 1];
                    any |= purpose == [0x55, 0x1D, 0x25, 0];
                }
                self.for_servers = servers || any;
                self.beyond_rustls |= any && !servers;
            }
            // How far any policy is allowed.
            54 => {
                value.integer(INTEGER).filter(|b| b.len() <= 8)?;
            }
            // Both key IDs must not be critical.
            14 | 35 => return None,
            _ => return Some(false),
        }
        Some(true)
    }

    /// Whether it names this host. A wildcard is a whole first label.
    pub fn is_for(&self, host: &ServerName) -> bool {
        let host = match host {
            ServerName::IpAddress(pki_types::IpAddr::V4(ip)) => {
                return self.names.ips.contains(&&ip.as_ref()[..]);
            }
            ServerName::IpAddress(pki_types::IpAddr::V6(ip)) => {
                let ip: &[u8] = ip.as_ref();
                let ip = if is_mapped(ip) { &ip[12..] } else { ip };
                return self.names.ips.contains(&ip);
            }
            other => other.to_str().to_ascii_lowercase(),
        };
        let whole = host.strip_suffix('.').unwrap_or(&host);
        self.names.dns.iter().any(|name| {
            let name = name.to_ascii_lowercase();
            if !(is_host(whole, false) && is_host(&name, true)) {
                return !name.is_empty() && name != "." && name == host;
            }
            match name.strip_prefix("*.") {
                Some(rest) => whole
                    .split_once('.')
                    .is_some_and(|(_, below)| below == rest),
                None => name == whole,
            }
        })
    }

    /// The hosts it is for, as rustls writes them in its errors.
    pub fn hosts(&self) -> Vec<String> {
        let names = self.names.dns.iter().map(|n| format!("DnsName({n:?})"));
        let address = |ip: &&[u8]| -> Option<IpAddr> {
            let v4 = <[u8; 4]>::try_from(*ip).map(Into::into);
            v4.or_else(|_| <[u8; 16]>::try_from(*ip).map(Into::into))
                .ok()
        };
        let ips = self.names.ips.iter().filter_map(address);
        names
            .chain(ips.map(|ip| format!("IpAddress({ip})")))
            .collect()
    }

    pub fn is_ca(&self) -> bool {
        self.basic.is_some_and(|(ca, _)| ca)
    }

    /// Whether this certificate may sign others, as Go's CheckSignatureFrom asks. An intermediate
    /// has to say that it is a CA, which a trusted certificate of an old version cannot.
    pub fn may_issue(&self, trusted: bool) -> bool {
        let ca = match self.basic {
            Some((ca, _)) => ca,
            None => trusted && self.version < 3,
        };
        ca && self.may_sign
    }

    /// `now` has no fractions of a second, so in the last one it has already ended for Go.
    pub fn is_current(&self, now: UnixTime) -> bool {
        self.from <= now && now < self.to
    }

    /// Whether `between` intermediates may stand between this certificate and the server's.
    pub fn may_be_above(&self, between: usize) -> bool {
        let most = self.basic.and_then(|(_, most)| most);
        most.is_none_or(|most| between as u64 <= most)
    }

    /// How likely it is that this certificate signed `child`, from the IDs of their keys: 0 is best.
    pub fn likeness(&self, child: &Certificate) -> u8 {
        match (self.key_id, child.issuer_key_id) {
            (a, b) if a == b => 0,
            ([], _) | (_, []) => 1,
            _ => 2,
        }
    }

    /// Whether Go takes `self` for a certificate that is in the chain already.
    pub fn is_in(&self, chain: &[&Certificate]) -> bool {
        let same = |c: &&&Certificate| c.subject == self.subject && c.key_info == self.key_info;
        for c in chain.iter().filter(same) {
            match (self.alternative, c.alternative) {
                (a, b) if a == b => return true,
                (None, _) | (_, None) => return false,
                _ => {}
            }
        }
        false
    }
}

/// Whether it can be the name of a host, or a pattern for one. Underscores are common though wrong.
fn is_host(name: &str, pattern: bool) -> bool {
    let labels = match name.strip_prefix("*.") {
        Some(rest) if pattern => rest,
        _ => name,
    };
    labels.split('.').all(|l| {
        let good = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        !l.is_empty() && !l.starts_with('-') && l.bytes().all(good)
    })
}

/// Whether every certificate has only names that the ones above it permit. The first is the server's.
pub fn names_allowed(chain: &[&Certificate]) -> bool {
    chain.iter().enumerate().all(|(i, c)| {
        let above = chain[i + 1..].iter().filter_map(|c| c.limits.as_ref());
        above.into_iter().all(|(permitted, excluded)| {
            c.alternative.is_none() || c.names.fit(permitted, excluded)
        })
    })
}

impl Names<'_> {
    fn fit(&self, permitted: &Names, excluded: &Names) -> bool {
        fn check<T, L>(
            all: &[T],
            yes: &[L],
            no: &[L],
            below: impl Fn(&T, &L, bool) -> bool,
        ) -> bool {
            all.iter().all(|n| {
                (yes.is_empty() || yes.iter().any(|l| below(n, l, true)))
                    && !no.iter().any(|l| below(n, l, false))
            })
        }
        let address = |ip: &&[u8], net: &&[u8], _| {
            let (base, mask) = net.split_at(net.len() / 2);
            let same = |i: usize| (ip[i] ^ base[i]) & mask[i] == 0;
            ip.len() == base.len() && (0..ip.len()).all(same)
        };
        let email = |e: &&str, limit: &&str, yes: bool| match (mailbox(e), mailbox(limit)) {
            (Some((name, host)), Some((only, at))) => name == only && host.eq_ignore_ascii_case(at),
            (Some((_, host)), None) => is_below(host, limit, yes),
            (None, _) => false,
        };
        self.dns.iter().all(|n| domain(n, false))
            && self
                .uris
                .iter()
                .all(|h| !h.is_empty() && !is_address(h) && domain(h, false))
            && self.emails.iter().all(|e| mailbox(e).is_some())
            && check(&self.dns, &permitted.dns, &excluded.dns, |n, l, yes| {
                is_below(n, l, yes)
            })
            && check(&self.uris, &permitted.uris, &excluded.uris, |n, l, yes| {
                is_below(n, l, yes)
            })
            && check(&self.emails, &permitted.emails, &excluded.emails, email)
            && check(&self.ips, &permitted.ips, &excluded.ips, address)
    }
}

/// Whether `name` is `limit` or below it. ".example.com" is only what is below. A wildcard is also
/// excluded when it could stand for the excluded name.
fn is_below(name: &str, limit: &str, permitted: bool) -> bool {
    let (name, limit) = (name.to_ascii_lowercase(), limit.to_ascii_lowercase());
    let parent = |s: &str| s.find('.').map(|i| s[i..].to_string());
    if !permitted
        && name.starts_with('*')
        && parent(&name).is_some_and(|p| Some(p) == parent(&limit))
    {
        return true;
    }
    name.strip_suffix(&limit).is_some_and(|rest| {
        limit.is_empty() || limit.starts_with('.') || rest.is_empty() || rest.ends_with('.')
    })
}

fn is_address(host: &str) -> bool {
    host.starts_with('[') || host.parse::<IpAddr>().is_ok()
}

/// Go's domainNameValid: visible ASCII in labels that are not empty.
fn domain(name: &str, constraint: bool) -> bool {
    let labels = match name.strip_prefix('.') {
        Some(rest) if constraint => rest,
        _ => name,
    };
    name.is_empty()
        || labels
            .split('.')
            .all(|l| !l.is_empty() && l.bytes().all(|b| (33..=126).contains(&b)))
}

/// The local part and the domain of an address. Unlike Go, not of one with quotes or escapes.
fn mailbox(address: &str) -> Option<(&str, &str)> {
    let (local, host) = address.split_once('@')?;
    let known = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.".contains(c);
    let good = !local.is_empty()
        && local.chars().all(known)
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && domain(host, false)
        && !host.contains('@');
    good.then_some((local, host))
}

fn ascii(b: &[u8]) -> Option<&str> {
    std::str::from_utf8(b).ok().filter(|s| s.is_ascii())
}

fn alternative_names(mut value: Der) -> Option<Names> {
    let mut names = Names::default();
    let mut list = value.take(SEQUENCE)?;
    while !list.0.is_empty() {
        let (tag, Der(name), _) = list.any()?;
        match tag {
            0x81 => names.emails.push(ascii(name)?),
            0x82 => names.dns.push(ascii(name)?),
            0x86 => {
                let url = Url::read(ascii(name)?).ok()?;
                if !domain(&url.host, false) {
                    return None;
                }
                // An address keeps its brackets, by which it is told from a name.
                names.uris.push(match url.host_and_port().0 {
                    _ if url.host.starts_with('[') => url.host.clone(),
                    host => host.to_ascii_lowercase(),
                });
            }
            0x87 if name.len() == 4 || (name.len() == 16 && !is_mapped(name)) => {
                names.ips.push(name);
            }
            0x87 => return None,
            _ => {}
        }
    }
    Some(names)
}

/// Whether 16 bytes are an IPv4 address in the form for IPv6.
fn is_mapped(ip: &[u8]) -> bool {
    ip[..10] == [0; 10] && ip[10..12] == [0xFF; 2]
}

fn constraint_names<'a>(list: Der<'a>, known: &mut bool) -> Option<Names<'a>> {
    let mut names = Names::default();
    list.each(SEQUENCE, |mut part| {
        let (tag, Der(name), _) = part.any()?;
        match tag {
            0x81 => {
                let email = ascii(name)?;
                let good = if email.contains('@') {
                    mailbox(email).is_some()
                } else {
                    domain(email, true)
                };
                names.emails.push(good.then_some(email)?);
            }
            0x82 => names.dns.push(ascii(name).filter(|n| domain(n, true))?),
            0x86 => {
                let host = ascii(name).filter(|n| domain(n, true) && !is_address(n))?;
                names.uris.push(host.into());
            }
            0x87 => {
                let (ip, mask) = name.split_at(name.len() / 2);
                let ones: u32 = mask.iter().map(|b| b.leading_ones()).sum();
                let all: u32 = mask.iter().map(|b| b.count_ones()).sum();
                let straight = mask
                    .iter()
                    .skip_while(|b| **b == 0xFF)
                    .skip(1)
                    .all(|b| *b == 0);
                let sized = name.len() == 8 || (name.len() == 32 && !is_mapped(ip));
                names
                    .ips
                    .push((sized && ones == all && straight).then_some(name)?);
            }
            _ => *known = false,
        }
        Some(())
    })?;
    Some(names)
}

fn check_access(mut value: Der) -> Option<()> {
    value.take(SEQUENCE)?.each(SEQUENCE, |mut place| {
        place.oid()?;
        place.optional(0x86).map(|_| ())
    })
}

fn check_revocation_points(mut value: Der) -> Option<()> {
    value.take(SEQUENCE)?.each(SEQUENCE, |mut point| {
        if let Some(mut name) = point.optional(0xA0)? {
            let mut full = name.take(0xA0)?;
            while full.next_is(0x86) {
                full.take(0x86)?;
            }
        }
        Some(())
    })
}

/// An identifier without a limit for its numbers.
fn policy_id(id: &[u8]) -> bool {
    let starts = |i: usize| i == 0 || id[i - 1] & 0x80 == 0;
    id.last().is_some_and(|b| b & 0x80 == 0) && !(0..id.len()).any(|i| starts(i) && id[i] == 0x80)
}

/// The identifier of an algorithm and its parameters, if any.
fn algorithm_parts(mut algorithm: Der<'_>) -> Option<(&[u8], &[u8])> {
    let id = algorithm.oid()?;
    let parameters = if algorithm.0.is_empty() {
        &[]
    } else {
        algorithm.any()?.2
    };
    Some((id, parameters))
}

/// Checks the form of a public key of a kind that Go knows. Whether a point is on its curve is not
/// checked here.
fn check_key(algorithm: Der, key: &[u8]) -> Option<()> {
    const P224: &[u8] = &[6, 5, 0x2B, 0x81, 4, 0, 0x21];
    const P256: &[u8] = &[6, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7];
    const P384: &[u8] = &[6, 5, 0x2B, 0x81, 4, 0, 0x22];
    const P521: &[u8] = &[6, 5, 0x2B, 0x81, 4, 0, 0x23];
    let (id, parameters) = algorithm_parts(algorithm)?;
    let good = match id {
        // RSA
        [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 1, 1] => {
            let mut numbers = Der(key).take(SEQUENCE)?;
            let positive = |b: &&[u8]| b[0] & 0x80 == 0 && **b != [0];
            let modulus = numbers.integer(INTEGER).filter(positive)?;
            let exponent = numbers.integer(INTEGER).filter(positive)?;
            let modulus = modulus.strip_prefix(&[0]).unwrap_or(modulus);
            // Go refuses a server that sends a key of more than 8192 bits.
            parameters == [5, 0] && exponent.len() <= 4 && modulus.len() <= 1024
        }
        // ECDSA
        [0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1] => {
            let size = match parameters {
                P224 => 28,
                P256 => 32,
                P384 => 48,
                P521 => 66,
                _ => return None,
            };
            key.len() == 1 + 2 * size && key[0] == 4
        }
        // X25519 and Ed25519
        [0x2B, 0x65, 0x6E | 0x70] => parameters.is_empty() && key.len() == 32,
        _ => true,
    };
    good.then_some(())
}

fn check_name(name: &[u8]) -> Option<()> {
    Der(name).take(SEQUENCE)?.each(SET, |set| {
        set.each(SEQUENCE, |mut attribute| {
            attribute.oid()?;
            let mut value = attribute;
            let (tag, Der(text), _) = attribute.any()?;
            let printable = |b: &u8| b.is_ascii_alphanumeric() || b" '()+,-./:=?*&".contains(b);
            let good = match tag {
                BOOLEAN => value.boolean().is_some(),
                INTEGER => value.integer(INTEGER).is_some_and(|b| b.len() <= 8),
                BITS => value.bits().is_some(),
                OID => value.oid().is_some(),
                0x0C => std::str::from_utf8(text).is_ok(),
                0x12 => text.iter().all(|b| b.is_ascii_digit() || *b == b' '),
                0x13 => text.iter().all(printable),
                0x16 => text.is_ascii(),
                0x17 | 0x18 => value.time().is_some(),
                0x1E => is_bmp(text),
                _ => true,
            };
            good.then_some(())
        })
    })
}

/// Whether a text is UCS-2 without surrogates and what is no character.
fn is_bmp(text: &[u8]) -> bool {
    text.len().is_multiple_of(2)
        && text.chunks(2).all(|c| {
            let c = u16::from_be_bytes([c[0], c[1]]);
            !matches!(c, 0xD800..=0xDFFF | 0xFDD0..=0xFDEF | 0xFFFE | 0xFFFF)
        })
}
