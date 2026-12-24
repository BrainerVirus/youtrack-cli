//! The plain text of YouTrack's HTML command descriptions, such as
//! `Set Assignee <span class="bold">admin</span>`.

/// The names of the characters from U+00A0 to U+00FF, in order. They, and `SHORT`, also count without
/// their semicolon.
const LATIN: &str = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy reg macr deg plusmn \
    sup2 sup3 acute micro para middot cedil sup1 ordm raquo frac14 frac12 frac34 iquest Agrave \
    Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave Eacute Ecirc Euml Igrave Iacute Icirc \
    Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times Oslash Ugrave Uacute Ucirc Uuml Yacute \
    THORN szlig agrave aacute acirc atilde auml aring aelig ccedil egrave eacute ecirc euml \
    igrave iacute icirc iuml eth ntilde ograve oacute ocirc otilde ouml divide oslash ugrave \
    uacute ucirc uuml yacute thorn yuml";
const SHORT: &str = "quot=22 QUOT=22 amp=26 AMP=26 lt=3c LT=3c gt=3e GT=3e COPY=a9 REG=ae";
/// The other names of HTML 4, and apos.
const OTHERS: &str = "quot=22 amp=26 apos=27 lt=3c gt=3e OElig=152 oelig=153 Scaron=160 scaron=161 Yuml=178 \
    fnof=192 circ=2c6 tilde=2dc Alpha=391 Beta=392 Gamma=393 Delta=394 Epsilon=395 Zeta=396 \
    Eta=397 Theta=398 Iota=399 Kappa=39a Lambda=39b Mu=39c Nu=39d Xi=39e Omicron=39f Pi=3a0 \
    Rho=3a1 Sigma=3a3 Tau=3a4 Upsilon=3a5 Phi=3a6 Chi=3a7 Psi=3a8 Omega=3a9 alpha=3b1 beta=3b2 \
    gamma=3b3 delta=3b4 epsilon=3b5 zeta=3b6 eta=3b7 theta=3b8 iota=3b9 kappa=3ba lambda=3bb \
    mu=3bc nu=3bd xi=3be omicron=3bf pi=3c0 rho=3c1 sigmaf=3c2 sigma=3c3 tau=3c4 upsilon=3c5 \
    phi=3c6 chi=3c7 psi=3c8 omega=3c9 thetasym=3d1 upsih=3d2 piv=3d6 ensp=2002 emsp=2003 \
    thinsp=2009 zwnj=200c zwj=200d lrm=200e rlm=200f ndash=2013 mdash=2014 lsquo=2018 rsquo=2019 \
    sbquo=201a ldquo=201c rdquo=201d bdquo=201e dagger=2020 Dagger=2021 bull=2022 hellip=2026 \
    permil=2030 prime=2032 Prime=2033 lsaquo=2039 rsaquo=203a oline=203e frasl=2044 euro=20ac \
    image=2111 weierp=2118 real=211c trade=2122 alefsym=2135 larr=2190 uarr=2191 rarr=2192 \
    darr=2193 harr=2194 crarr=21b5 lArr=21d0 uArr=21d1 rArr=21d2 dArr=21d3 hArr=21d4 forall=2200 \
    part=2202 exist=2203 empty=2205 nabla=2207 isin=2208 notin=2209 ni=220b prod=220f sum=2211 \
    minus=2212 lowast=2217 radic=221a prop=221d infin=221e ang=2220 and=2227 or=2228 cap=2229 \
    cup=222a int=222b there4=2234 sim=223c cong=2245 asymp=2248 ne=2260 equiv=2261 le=2264 \
    ge=2265 sub=2282 sup=2283 nsub=2284 sube=2286 supe=2287 oplus=2295 otimes=2297 perp=22a5 \
    sdot=22c5 lceil=2308 rceil=2309 lfloor=230a rfloor=230b loz=25ca spades=2660 clubs=2663 \
    hearts=2665 diams=2666 lang=27e8 rang=27e9";
/// What browsers read for the numbers 128 to 159, as in Windows-1252.
const WINDOWS: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// The character called `name`, which ends in its semicolon if it has one.
fn named(name: &str) -> Option<char> {
    let bare = name.strip_suffix(';').unwrap_or(name);
    if let Some(at) = LATIN.split(' ').position(|n| n == bare) {
        return char::from_u32(0xA0 + u32::try_from(at).ok()?);
    }
    let others = if bare == name { "" } else { OTHERS };
    let mut all = SHORT.split(' ').chain(others.split(' '));
    let code = all.find_map(|e| e.strip_prefix(bare)?.strip_prefix('='))?;
    char::from_u32(u32::from_str_radix(code, 16).ok()?)
}

/// The character of the entity at the start of `s` and its length, as Go's html.UnescapeString reads
/// it: a known name may be followed by more letters.
fn entity(s: &str) -> Option<(char, usize)> {
    let rest = s.strip_prefix('&')?;
    if let Some(number) = rest.strip_prefix('#') {
        let (digits, radix, start) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16, 3),
            None => (number, 10, 2),
        };
        let len = digits.chars().take_while(|c| c.is_digit(radix)).count();
        let closed = digits[len..].starts_with(';');
        let end = start + len + usize::from(closed);
        // Go wants four bytes, whatever they are.
        if s.len() <= 3 || end <= 3 {
            return None;
        }
        let code = digits[..len].chars().fold(0u32, |n, c| {
            n.saturating_mul(radix)
                .saturating_add(c.to_digit(radix).unwrap_or(0))
        });
        let c = match code {
            0 => None,
            0x80..=0x9F => WINDOWS.chars().nth(code as usize - 0x80),
            code => char::from_u32(code),
        };
        return Some((c.unwrap_or('\u{FFFD}'), end));
    }
    let len = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let len = len + usize::from(rest[len..].starts_with(';'));
    if let Some(c) = named(&rest[..len]) {
        return Some((c, len + 1));
    }
    // The longest name that needs no semicolon has six letters.
    (2..=len.saturating_sub(1).min(6))
        .rev()
        .find_map(|n| Some((named(&rest[..n])?, n + 1)))
}

/// The length of the tag at the start of `s`. Only "<" or "</" and a letter start one, so "a < b"
/// stays.
fn tag(s: &str) -> Option<usize> {
    let name = s.strip_prefix('<')?;
    let name = name.strip_prefix('/').unwrap_or(name);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let end = 1 + s[1..].find(['<', '>'])?;
    s[end..].starts_with('>').then_some(end + 1)
}

/// `s` without tags, then with its entities decoded, so an escaped "&lt;b&gt;" stays as text.
pub fn plain_text(s: &str) -> String {
    let mut bare = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('<') {
        bare += &rest[..at];
        rest = &rest[at..];
        let skip = tag(rest).unwrap_or(0);
        if skip == 0 {
            bare.push('<');
        }
        rest = &rest[skip.max(1)..];
    }
    bare += rest;
    let mut out = String::with_capacity(bare.len());
    let mut rest = bare.as_str();
    while let Some(at) = rest.find('&') {
        out += &rest[..at];
        rest = &rest[at..];
        let (c, len) = entity(rest).unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[len..];
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_html_it_drops_tags_and_decodes_entities_as_go() {
        for (html, want) in [
            (
                "Set Assignee <span class=\"bold\">R&amp;D</span>",
                "Set Assignee R&D",
            ),
            ("a < b > c", "a < b > c"),
            ("Set <i>x</i> &lt;b&gt; 1<2", "Set x <b> 1<2"),
            ("<b <i>x</i", "<b x</i"),
            (
                "&eacute;&eacute &euro;&euro &apos;&hellip;&thetasym;",
                "éé €&euro '…ϑ",
            ),
            ("&#128;&#x41;&#x41 &#0;&#xD800; &#1114112;", "€AA �� �"),
            (
                "&notit; &ampx;&AMP;&copy2 &ltfoo &nope;",
                "¬it; &x;&©2 <foo &nope;",
            ),
            ("&#; &#x; &; & &#5", "&#; � &; & &#5"),
        ] {
            assert_eq!(plain_text(html), want, "{html}");
        }
    }
}
