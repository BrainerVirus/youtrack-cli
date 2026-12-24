//! Uploading files: the checks before any request, their media types and the multipart body, which
//! is read from disk while it is sent.
//!
//! The media type rules are those of Go's mime and net/http packages (Copyright 2009 The Go
//! Authors, BSD-3-Clause; see NOTICE).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::File;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{Cursor, Error, Read};
use std::path::Path;
use std::rc::Rc;

use super::files::Attachment;
use crate::config::named_file;
use crate::config::os_error;
use crate::fault::{Fault, Result};
use crate::http::{Client, Upload, decode};

/// A file to attach.
#[derive(Clone)]
pub struct LocalFile {
    /// The attachment's name, which a comment's text refers to.
    pub name: String,
    kind: String,
    path: String,
    size: u64,
    /// The content of a pipe, which can be read only once.
    data: Option<Rc<[u8]>>,
}

/// The last element of a path, as Go's filepath.Base.
pub fn base_name(path: &str) -> &str {
    let separator = |c| c == '/' || cfg!(windows) && c == '\\';
    if path.is_empty() {
        return ".";
    }
    match path.trim_end_matches(separator) {
        "" => std::path::MAIN_SEPARATOR_STR,
        p => p.rsplit(separator).next().unwrap_or(p),
    }
}

/// Checks files before any request, so that a missing one sends nothing. A regular file must open
/// and read; a pipe is read whole; anything else is refused, as are two files with one name.
pub fn check_files(paths: &[String]) -> Result<Vec<LocalFile>> {
    let names: Vec<&str> = paths.iter().map(|p| base_name(p)).collect();
    for (i, name) in names.iter().enumerate() {
        if let Some(first) = names[..i].iter().position(|n| n == name) {
            return Err(Fault::Other(format!(
                "cannot attach {} and {}: both are named {name}",
                paths[first], paths[i]
            )));
        }
    }
    let check = |(path, name): (&String, &str)| {
        check_file(path, name).map_err(|why| Fault::Other(format!("cannot attach {path}: {why}")))
    };
    paths.iter().zip(names).map(check).collect()
}

#[cfg(unix)]
fn is_pipe(kind: std::fs::FileType) -> bool {
    std::os::unix::fs::FileTypeExt::is_fifo(&kind)
}

#[cfg(not(unix))]
fn is_pipe(_: std::fs::FileType) -> bool {
    false
}

fn check_file(path: &str, name: &str) -> std::result::Result<LocalFile, String> {
    let failed = |step: &str, e: &Error| format!("{step} {path}: {}", os_error(e));
    // Go names the call that failed.
    let step = if cfg!(windows) {
        "GetFileAttributesEx"
    } else {
        "stat"
    };
    let found = std::fs::metadata(named_file(path)).map_err(|e| failed(step, &e))?;
    let pipe = is_pipe(found.file_type());
    if !found.is_file() && !pipe {
        return Err("not a regular file".into());
    }
    let mut file = File::open(named_file(path)).map_err(|e| failed("open", &e))?;
    let mut head = vec![];
    let (size, data) = if pipe {
        let read = file.read_to_end(&mut head);
        read.map_err(|e| failed("read", &e))?;
        (head.len() as u64, Some(Rc::from(&head[..])))
    } else {
        // The path may name something else by now.
        let found = file.metadata().map_err(|e| failed("stat", &e))?;
        if !found.is_file() {
            return Err("not a regular file".into());
        }
        let read = file.take(SNIFFED as u64).read_to_end(&mut head);
        read.map_err(|e| failed("read", &e))?;
        (found.len(), None)
    };
    Ok(LocalFile {
        name: name.into(),
        kind: media_type(name, &head),
        path: path.into(),
        size,
        data,
    })
}

/// Uploads files in one request and returns the attachments YouTrack made of them.
pub fn send_files(c: &Client, path: &str, files: &[LocalFile]) -> Result<Vec<Attachment>> {
    let path = format!("{path}/attachments?fields=id,name,size,mimeType");
    let boundary = boundary();
    let mut length = 0;
    let mut heads = vec![];
    for (i, f) in files.iter().enumerate() {
        let start = if i > 0 { "\r\n" } else { "" };
        let head = format!(
            "{start}--{boundary}\r\nContent-Disposition: form-data; {}; name=\"files[{i}]\"\r\nContent-Type: {}\r\n\r\n",
            parameter("filename", &f.name),
            f.kind
        );
        length += head.len() as u64 + f.size;
        heads.push(head);
    }
    let end = format!("\r\n--{boundary}--\r\n");
    // A file's own failure is reported by itself, not as that of the request.
    let failed = Rc::new(RefCell::new(None));
    let open = || {
        let mut parts = VecDeque::new();
        for (f, head) in files.iter().zip(&heads) {
            parts.push_back(Part::Text(Cursor::new(head.clone().into_bytes())));
            let from: Box<dyn Read> = match &f.data {
                Some(data) => Box::new(Cursor::new(data.clone())),
                None => Box::new(File::open(named_file(&f.path)).map_err(|e| {
                    let p = &f.path;
                    let why = format!("cannot attach {p}: open {p}: {}", os_error(&e));
                    *failed.borrow_mut() = Some(why.clone());
                    Error::other(why)
                })?),
            };
            parts.push_back(Part::File {
                from,
                name: f.name.clone(),
                path: f.path.clone(),
                size: f.size,
                left: f.size,
            });
        }
        parts.push_back(Part::Text(Cursor::new(end.clone().into_bytes())));
        let failed = failed.clone();
        Ok(Box::new(Multipart { parts, failed }) as Box<dyn Read>)
    };
    let body = Upload {
        content_type: format!("multipart/form-data; boundary={boundary}"),
        length: length + end.len() as u64,
        open: &open,
    };
    let answer = c.upload(&path, &body);
    if let (Err(_), Some(why)) = (&answer, failed.borrow_mut().take()) {
        return Err(Fault::Other(why));
    }
    let created: Option<Vec<Attachment>> = decode(&path, &answer?, &mut vec![])?;
    Ok(created.unwrap_or_default())
}

/// 60 random hex digits, as Go makes them. They only have to be absent from the files.
fn boundary() -> String {
    let digits = (0..4).map(|_| format!("{:016x}", RandomState::new().build_hasher().finish()));
    digits.collect::<String>()[..60].into()
}

enum Part {
    Text(Cursor<Vec<u8>>),
    File {
        from: Box<dyn Read>,
        name: String,
        path: String,
        size: u64,
        left: u64,
    },
}

/// The parts one after the other. A file that is not as long as it was fails before its last byte
/// is given, so a body never disagrees with its Content-Length.
struct Multipart {
    parts: VecDeque<Part>,
    failed: Rc<RefCell<Option<String>>>,
}

impl Read for Multipart {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while let Some(part) = self.parts.front_mut() {
            let n = match part {
                Part::Text(text) => text.read(out)?,
                Part::File {
                    from,
                    name,
                    path,
                    size,
                    left,
                } => {
                    let failed = |e: Error| {
                        let why = format!("reading {name}: read {path}: {}", os_error(&e));
                        Error::other(why)
                    };
                    let room = out.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                    let n = from.read(&mut out[..room]).map_err(failed)?;
                    let had = *left;
                    *left -= n as u64;
                    let changed = if n == 0 && had > 0 {
                        let got = *size - had;
                        format!(
                            "{name} changed during the upload: it was {size} bytes, {got} were read"
                        )
                    } else if *left == 0 && from.read(&mut [0]).is_ok_and(|n| n > 0) {
                        format!("{name} grew during the upload: it was {size} bytes")
                    } else {
                        String::new()
                    };
                    if !changed.is_empty() {
                        *self.failed.borrow_mut() = Some(changed.clone());
                        return Err(Error::other(changed));
                    }
                    if *left == 0 {
                        self.parts.pop_front();
                    }
                    n
                }
            };
            if n > 0 || out.is_empty() {
                return Ok(n);
            }
            if matches!(self.parts.front(), Some(Part::Text(t)) if t.position() >= t.get_ref().len() as u64)
            {
                self.parts.pop_front();
            }
        }
        Ok(0)
    }
}

/// A header parameter as Go's mime.FormatMediaType writes it: a plain word as it is, other ASCII
/// in quotes, the rest percent-encoded (RFC 2231).
fn parameter(name: &str, value: &str) -> String {
    let special = |b: u8| b"()<>@,;:\\\"/[]?=".contains(&b);
    let word = |b: u8| b > b' ' && b < 0x7F && !special(b);
    if value
        .bytes()
        .any(|b| !(b' '..=b'~').contains(&b) && b != b'\t')
    {
        let mut out = format!("{name}*=utf-8''");
        for b in value.bytes() {
            if word(b) && !b"*'%".contains(&b) {
                out.push(b as char);
            } else {
                out += &format!("%{b:02X}");
            }
        }
        out
    } else if !value.is_empty() && value.bytes().all(word) {
        format!("{name}={value}")
    } else {
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{name}=\"{value}\"")
    }
}

/// A file's media type by its extension, else by its first bytes, without parameters.
fn media_type(name: &str, head: &[u8]) -> String {
    let kind = name
        .rfind('.')
        .and_then(|dot| by_extension(&name[dot..]))
        .unwrap_or_else(|| sniff(head).into());
    let kind = kind.split(';').next().unwrap_or_default().trim();
    kind.to_ascii_lowercase()
}

fn built_in(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".ai" | ".eps" | ".ps" => "application/postscript",
        ".apk" => "application/vnd.android.package-archive",
        ".apng" => "image/apng",
        ".avif" => "image/avif",
        ".bin" | ".com" | ".exe" => "application/octet-stream",
        ".bmp" => "image/bmp",
        ".css" => "text/css",
        ".csv" => "text/csv",
        ".doc" => "application/msword",
        ".docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ".ehtml" | ".htm" | ".html" | ".shtml" => "text/html",
        ".eml" => "message/rfc822",
        ".flac" => "audio/flac",
        ".gif" => "image/gif",
        ".gz" => "application/gzip",
        ".ico" => "image/vnd.microsoft.icon",
        ".ics" => "text/calendar",
        ".jfif" | ".jpeg" | ".jpg" | ".pjp" | ".pjpeg" => "image/jpeg",
        ".js" | ".mjs" => "text/javascript",
        ".json" => "application/json",
        ".m4a" => "audio/mp4",
        ".mp3" => "audio/mpeg",
        ".mp4" => "video/mp4",
        ".oga" | ".ogg" | ".opus" => "audio/ogg",
        ".ogv" => "video/ogg",
        ".pdf" => "application/pdf",
        ".png" => "image/png",
        ".ppt" => "application/vnd.ms-powerpoint",
        ".pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ".rdf" => "application/rdf+xml",
        ".rtf" => "application/rtf",
        ".svg" => "image/svg+xml",
        ".text" | ".txt" => "text/plain",
        ".tif" | ".tiff" => "image/tiff",
        ".vtt" => "text/vtt",
        ".wasm" => "application/wasm",
        ".wav" => "audio/wav",
        ".weba" => "audio/webm",
        ".webm" => "video/webm",
        ".webp" => "image/webp",
        ".xbl" | ".xml" | ".xsl" => "text/xml",
        ".xbm" => "image/x-xbitmap",
        ".xht" | ".xhtml" => "application/xhtml+xml",
        ".xls" => "application/vnd.ms-excel",
        ".xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ".zip" => "application/zip",
        _ => return None,
    })
}

/// The type the registry gives an extension, whatever its case, before Go's own table.
#[cfg(windows)]
fn by_extension(ext: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CLASSES_ROOT, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let lower = ext.to_lowercase();
    let own = || built_in(&lower).map(String::from);
    if ext.len() < 2 {
        return own();
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide(ext), wide("Content Type"));
    let mut text = [0u16; 256];
    let mut size = u32::try_from(size_of_val(&text)).unwrap_or_default();
    // SAFETY: both names end in NUL and outlive the call, and `size` is the size of `text` in
    // bytes, which the call never writes past.
    let status = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    let kind = String::from_utf16_lossy(&text[..end]);
    // Go ignores the "text/plain" that some programs register for JavaScript.
    let wrong = lower == ".js" && kind.starts_with("text/plain");
    if status != 0 || wrong || !kind.contains('/') {
        return own();
    }
    Some(kind)
}

/// The type Go's own table or the system's gives an extension: as written, else in any case.
#[cfg(not(windows))]
fn by_extension(ext: &str) -> Option<String> {
    const GLOBS: [&str; 2] = ["/usr/local/share/mime/globs2", "/usr/share/mime/globs2"];
    const TYPES: [&str; 4] = [
        "/etc/mime.types",
        "/etc/apache2/mime.types",
        "/etc/apache/mime.types",
        "/etc/httpd/conf/mime.types",
    ];
    let read = |file: &&str| std::fs::read(file).ok().filter(|_| cfg!(unix));
    if let Some(globs) = GLOBS.iter().find_map(read) {
        return match built_in(ext) {
            Some(kind) => Some(kind.into()),
            None => from_globs(&String::from_utf8_lossy(&globs), ext),
        };
    }
    let texts: Vec<Vec<u8>> = TYPES.iter().filter_map(read).collect();
    let texts = texts.iter().map(|t| String::from_utf8_lossy(t));
    from_types(&texts.collect::<Vec<_>>().join("\n"), ext)
}

#[cfg(any(not(windows), test))]
/// Looks in a freedesktop globs2 file, whose lines are weight:type:*.ext. The first line of an
/// extension counts, and of those that differ only by case the last extension.
fn from_globs(globs: &str, ext: &str) -> Option<String> {
    let lower = ext.to_lowercase();
    let mut any_case = built_in(&lower);
    let mut seen: Vec<&str> = vec![];
    for line in globs.lines().filter(|l| !l.starts_with('#')) {
        let mut parts = line.split(':');
        let (Some(_), Some(kind), Some(glob)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Some(own) = glob.strip_prefix('*').filter(|g| g.len() > 1) else {
            continue;
        };
        if own == ext {
            return Some(kind.into());
        }
        if own.to_lowercase() == lower && !seen.contains(&own) && built_in(own).is_none() {
            seen.push(own);
            any_case = Some(kind);
        }
    }
    any_case.map(String::from)
}

#[cfg(any(not(windows), test))]
/// Looks in mime.types files, whose lines are a type and its extensions. The last line counts.
fn from_types(types: &str, ext: &str) -> Option<String> {
    let lower = ext.to_lowercase();
    let (mut exact, mut any_case) = (built_in(ext), built_in(&lower));
    for line in types.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let mut words = line.split_whitespace();
        let Some(kind) = words.next() else { continue };
        for own in words.take_while(|w| !w.starts_with('#')) {
            if ext.strip_prefix('.') == Some(own) {
                exact = Some(kind);
            }
            if lower.strip_prefix('.') == Some(&own.to_lowercase()) {
                any_case = Some(kind);
            }
        }
    }
    exact.or(any_case).map(String::from)
}

/// How much of a file its type is guessed from.
const SNIFFED: usize = 512;

/// The media type of data by the WHATWG rules, as Go's http.DetectContentType.
fn sniff(data: &[u8]) -> &'static str {
    const TAGS: [&str; 17] = [
        "<!DOCTYPE HTML",
        "<HTML",
        "<HEAD",
        "<SCRIPT",
        "<IFRAME",
        "<H1",
        "<DIV",
        "<FONT",
        "<TABLE",
        "<A",
        "<STYLE",
        "<TITLE",
        "<B",
        "<BODY",
        "<BR",
        "<P",
        "<!--",
    ];
    /// A "?" stands for any byte.
    const MAGIC: &[(&[u8], &str)] = &[
        (b"%PDF-", "application/pdf"),
        (b"%!PS-Adobe-", "application/postscript"),
        (b"\xFE\xFF??", "text/plain"),
        (b"\xFF\xFE??", "text/plain"),
        (b"\xEF\xBB\xBF?", "text/plain"),
        (b"\0\0\x01\0", "image/x-icon"),
        (b"\0\0\x02\0", "image/x-icon"),
        (b"BM", "image/bmp"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"RIFF????WEBPVP", "image/webp"),
        (b"\x89PNG\r\n\x1A\n", "image/png"),
        (b"\xFF\xD8\xFF", "image/jpeg"),
        (b"FORM????AIFF", "audio/aiff"),
        (b"ID3", "audio/mpeg"),
        (b"OggS\0", "application/ogg"),
        (b"MThd\0\0\0\x06", "audio/midi"),
        (b"RIFF????AVI ", "video/avi"),
        (b"RIFF????WAVE", "audio/wave"),
    ];
    const LATER: &[(&[u8], &str)] = &[
        (b"\x1A\x45\xDF\xA3", "video/webm"),
        (
            b"??????????????????????????????????LP",
            "application/vnd.ms-fontobject",
        ),
        (b"\0\x01\0\0", "font/ttf"),
        (b"OTTO", "font/otf"),
        (b"ttcf", "font/collection"),
        (b"wOFF", "font/woff"),
        (b"wOF2", "font/woff2"),
        (b"\x1F\x8B\x08", "application/x-gzip"),
        (b"PK\x03\x04", "application/zip"),
        (b"Rar!\x1A\x07\0", "application/x-rar-compressed"),
        (b"Rar!\x1A\x07\x01\0", "application/x-rar-compressed"),
        (b"\0asm", "application/wasm"),
    ];
    let data = &data[..data.len().min(SNIFFED)];
    let blank = |b: &u8| matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ');
    let start = data.iter().position(|b| !blank(b)).unwrap_or(data.len());
    let text = &data[start..];
    let tag = |t: &&str| {
        text.get(..t.len())
            .is_some_and(|own| own.eq_ignore_ascii_case(t.as_bytes()))
            && matches!(text.get(t.len()), Some(b' ' | b'>'))
    };
    let magic = |known: &[(&[u8], &'static str)]| {
        let fits = |m: &[u8]| {
            data.len() >= m.len() && m.iter().zip(data).all(|(m, b)| *m == b'?' || m == b)
        };
        known.iter().find(|(m, _)| fits(m)).map(|(_, kind)| *kind)
    };
    if TAGS.iter().any(tag) {
        return "text/html";
    }
    if text.starts_with(b"<?xml") {
        return "text/xml";
    }
    if let Some(kind) = magic(MAGIC) {
        return kind;
    }
    if is_mp4(data) {
        return "video/mp4";
    }
    if let Some(kind) = magic(LATER) {
        return kind;
    }
    let binary = |b: &u8| matches!(b, 0..=8 | 0x0B | 0x0E..=0x1A | 0x1C..=0x1F);
    if text.iter().any(binary) {
        "application/octet-stream"
    } else {
        "text/plain"
    }
}

fn is_mp4(data: &[u8]) -> bool {
    if data.len() < 12 || &data[4..8] != b"ftyp" {
        return false;
    }
    let size = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    // Bytes 12 to 15 are the version of the main brand.
    size <= data.len()
        && size.is_multiple_of(4)
        && (8..size)
            .step_by(4)
            .any(|at| at != 12 && data[at..].starts_with(b"mp4"))
}

/// Rewrites Markdown links and images in `body` that point at an attached file by its path to the
/// attachment's name, which YouTrack resolves.
pub fn inline_refs(mut body: String, paths: &[String]) -> String {
    for path in paths {
        let name = base_name(path);
        if name != path {
            body = body.replace(&format!("]({path})"), &format!("]({name})"));
        }
    }
    body
}

/// Go's filepath.Ext of a file name: from its last dot on.
pub fn extension(name: &str) -> &str {
    name.rfind('.').map_or("", |dot| &name[dot..])
}

/// `dir` and `name` as one clean path, as Go's filepath.Join.
pub fn join(dir: &str, name: &str) -> String {
    let path = Path::new(dir).join(name);
    let path = path.to_string_lossy();
    if !cfg!(windows) {
        return crate::config::clean(&path);
    }
    let path = path.replace('\\', "/");
    // The path of a share starts with two separators.
    let share = if path.starts_with("//") { "\\" } else { "" };
    share.to_string() + &crate::config::clean(&path).replace('/', "\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_first_bytes_it_guesses_the_type_as_go() {
        for (data, kind) in [
            (&b""[..], "text/plain"),
            (b"plain\n\x1B[0m", "text/plain"),
            (b"a\0b", "application/octet-stream"),
            (b" \n<html>", "text/html"),
            (b"<b", "text/plain"),
            (b"<bold>", "text/plain"),
            (b"<!-- x", "text/html"),
            (b" <?xml version", "text/xml"),
            (b"\x89PNG\r\n\x1A\n", "image/png"),
            (b"\x89PNG", "text/plain"),
            (b"RIFF1234WAVEfmt", "audio/wave"),
            (b"RIFF1234WEBPVP8", "image/webp"),
            (b"\0\0\0\x14ftypisom\0\0\0\0mp42", "video/mp4"),
            (b"\0\0\0\x10ftypisommp42", "application/octet-stream"),
            (b"\x1F\x8B\x08\0", "application/x-gzip"),
            (b"PK\x03\x04", "application/zip"),
        ] {
            assert_eq!(sniff(data), kind, "{}", String::from_utf8_lossy(data));
        }
    }

    #[test]
    fn given_an_extension_it_prefers_its_own_case_and_the_first_line() {
        let globs = "# x\n80:text/x-c:*.c\n50:text/x-c++:*.C\n50:text/late:*.c\n50:a/b:*.tar.*\n50:image/other:*.png\n";
        let at = |ext| from_globs(globs, ext);
        assert_eq!(at(".c").as_deref(), Some("text/x-c"));
        assert_eq!(at(".C").as_deref(), Some("text/x-c++"));
        assert_eq!(at(".PNG").as_deref(), Some("image/png"));
        assert_eq!(at(".none"), None);
        let types = "# x\ntext/x-c c h\ntext/x-own txt H # z\n";
        let at = |ext| from_types(types, ext);
        assert_eq!(at(".h").as_deref(), Some("text/x-c"));
        assert_eq!(at(".txt").as_deref(), Some("text/x-own"));
        assert_eq!(at(".z"), None);
    }

    #[test]
    fn given_a_file_name_it_is_written_as_a_header_parameter() {
        for (name, want) in [
            ("a.png", "f=a.png"),
            ("my \"shot\"\\.png", r#"f="my \"shot\"\\.png""#),
            ("año (1).txt", "f*=utf-8''a%C3%B1o%20%281%29.txt"),
        ] {
            assert_eq!(parameter("f", name), want);
        }
    }

    #[test]
    fn given_a_file_that_changed_size_the_body_fails_before_it_ends() {
        let read = |size: u64, data: &'static [u8]| {
            let failed = Rc::new(RefCell::new(None));
            let mut body = Multipart {
                parts: VecDeque::from([
                    Part::File {
                        from: Box::new(data),
                        name: "a".into(),
                        path: "/a".into(),
                        size,
                        left: size,
                    },
                    Part::Text(Cursor::new(b"end".to_vec())),
                ]),
                failed: failed.clone(),
            };
            let mut out = vec![];
            let done = body.read_to_end(&mut out);
            assert_eq!(done.is_err(), failed.borrow().is_some());
            failed.take().ok_or(String::from_utf8(out).unwrap())
        };
        assert_eq!(read(3, b"abc"), Err("abcend".into()));
        assert_eq!(read(0, b""), Err("end".into()));
        let grew = "a grew during the upload: it was 2 bytes";
        assert_eq!(read(2, b"abc").as_deref(), Ok(grew));
        assert_eq!(
            read(0, b"a").unwrap(),
            "a grew during the upload: it was 0 bytes"
        );
        let shrank = "a changed during the upload: it was 5 bytes, 3 were read";
        assert_eq!(read(5, b"abc").as_deref(), Ok(shrank));
    }
}
