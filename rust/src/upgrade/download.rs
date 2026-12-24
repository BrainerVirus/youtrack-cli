//! Downloads a release and returns its binary once the signature and the checksum hold.

use std::cell::RefCell;
use std::io::Read;
use std::thread::sleep;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::release::{API, Asset, GITHUB_JSON, GitHub, REPO, Release, parse_release};
use super::verifier::Verifier;
use super::web::{Request, WebError, is_https};
use crate::http::escape;

const MAX_SMALL: u64 = 1 << 20;
const MAX_ARCHIVE: u64 = 300 << 20;
const MAX_BINARY: u64 = 200 << 20;
/// The waits between attempts at one URL.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];

#[derive(Debug, Default)]
pub struct Failure {
    pub msg: String,
    /// A check failed, as opposed to the network.
    pub refused: bool,
    /// The HTTP status of a failed download, 0 for a connection that failed.
    http: Option<u16>,
    retry: bool,
}

fn refused(msg: String) -> Failure {
    Failure {
        msg: format!("refusing to upgrade: {msg}"),
        refused: true,
        ..Failure::default()
    }
}

fn failed(msg: String) -> Failure {
    Failure {
        msg,
        ..Failure::default()
    }
}

/// Go's names for the platform this binary runs on, as the archives use them.
pub fn platform() -> (&'static str, &'static str) {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        arch => arch,
    };
    (os, arch)
}

fn archive_name(version: &str, (os, arch): (&str, &str)) -> String {
    let ext = if os == "windows" { "zip" } else { "tar.gz" };
    format!("ytrack_{version}_{os}_{arch}.{ext}")
}

pub struct Downloader<'a> {
    pub github: &'a GitHub,
    pub verifier: &'a dyn Verifier,
    /// Told each time a file came through the API instead of its download URL.
    pub notice: fn(&str),
    /// The release as the API lists it, read when a release does not name its API URLs.
    pub listed: RefCell<Option<Release>>,
}

impl Downloader<'_> {
    pub fn binary(&self, rel: &Release) -> Result<Vec<u8>, Failure> {
        let (version, (os, arch)) = (rel.version(), platform());
        let archive_name = archive_name(version, (os, arch));
        let sums_name = format!("ytrack_{version}_checksums.txt");
        let bundle_name = format!("{sums_name}.sigstore.json");
        let unsigned = || {
            refused(format!(
                "release {} has no signature ({bundle_name})",
                rel.tag
            ))
        };
        let archive = rel.asset(&archive_name).ok_or_else(|| {
            failed(format!(
                "release {} has no build for {os}/{arch} ({archive_name})",
                rel.tag
            ))
        })?;
        let sums = rel
            .asset(&sums_name)
            .ok_or_else(|| refused(format!("release {} has no checksums file", rel.tag)))?;
        let bundle = rel.asset(&bundle_name).ok_or_else(unsigned)?;

        let sums = self.fetch(rel, &sums, MAX_SMALL)?;
        let bundle = self.fetch(rel, &bundle, MAX_SMALL).map_err(|e| {
            if rel.from_web && e.http == Some(404) {
                unsigned()
            } else {
                e
            }
        })?;
        self.verifier
            .verify(&bundle, &sums, &rel.tag)
            .map_err(|e| refused(format!("{sums_name}: {e}")))?;
        let want = expected_sha256(&sums, &archive_name).map_err(refused)?;
        let data = self.fetch(rel, &archive, MAX_ARCHIVE)?;
        let got = hex_sha256(&data);
        if got != want {
            return Err(refused(format!(
                "{archive_name}: checksum mismatch: got {got}, want {want}"
            )));
        }
        extract(&data, &archive_name, MAX_BINARY).map_err(refused)
    }

    /// Gets an asset from its download URL, else through the REST API: GitHub's CDN can keep
    /// serving an error for one asset. The checks run on the bytes either way.
    fn fetch(&self, rel: &Release, asset: &Asset, limit: u64) -> Result<Vec<u8>, Failure> {
        let first = match self.get_retrying(&asset.name, &asset.url, "", limit) {
            Err(e) if e.http.is_some() && !rel.from_web => e,
            done => return done,
        };
        let both = |e: Failure| Failure {
            msg: format!("{}; GitHub API fallback: {}", first.msg, e.msg),
            refused: e.refused,
            ..Failure::default()
        };
        let api_url = if asset.api_url.is_empty() {
            self.api_url(&rel.tag, &asset.name).map_err(both)?
        } else {
            asset.api_url.clone()
        };
        let data = self
            .get_retrying(&asset.name, &api_url, "application/octet-stream", limit)
            .map_err(both)?;
        (self.notice)(&format!(
            "{}; downloaded {} through the GitHub API instead",
            first.msg, asset.name
        ));
        Ok(data)
    }

    fn api_url(&self, tag: &str, name: &str) -> Result<String, Failure> {
        let mut listed = self.listed.borrow_mut();
        if listed.is_none() {
            let url = format!("{API}/repos/{REPO}/releases/tags/{}", escape(tag));
            let body =
                self.get_retrying(&format!("release {tag}"), &url, GITHUB_JSON, MAX_SMALL)?;
            let rel =
                parse_release(&body).map_err(|e| failed(format!("reading release {tag}: {e}")))?;
            *listed = Some(rel);
        }
        listed
            .as_ref()
            .and_then(|r| r.asset(name))
            .map(|a| a.api_url)
            .filter(|url| !url.is_empty())
            .ok_or_else(|| failed(format!("release {tag} lists no API URL for {name}")))
    }

    fn get_retrying(
        &self,
        name: &str,
        url: &str,
        accept: &str,
        limit: u64,
    ) -> Result<Vec<u8>, Failure> {
        for delay in RETRY_DELAYS {
            match self.get(name, url, accept, limit) {
                Err(e) if e.retry => sleep(delay),
                done => return done,
            }
        }
        self.get(name, url, accept, limit).map_err(|e| {
            if !e.retry {
                return e;
            }
            Failure {
                msg: format!("{} ({} attempts)", e.msg, RETRY_DELAYS.len() + 1),
                retry: false,
                ..e
            }
        })
    }

    /// One request. Only one with an Accept header goes to the REST API and may carry the token.
    fn get(&self, name: &str, url: &str, accept: &str, limit: u64) -> Result<Vec<u8>, Failure> {
        if !is_https(url) {
            return Err(refused(format!("{name} is not served over https")));
        }
        let token = if accept.is_empty() {
            String::new()
        } else {
            self.github.token_for(url)
        };
        let request = Request {
            accept,
            token: &token,
            ..Request::get(url)
        };
        let broken = |why: String| Failure {
            msg: format!("downloading {name}: {why}"),
            http: Some(0),
            retry: true,
            refused: false,
        };
        let mut answer = self.github.web.send(&request).map_err(|e| match e {
            WebError::OffHttps => refused(format!("{name} was redirected off https")),
            WebError::Failed(why) => broken(why),
        })?;
        if answer.status != 200 {
            return Err(Failure {
                msg: format!("downloading {name} from {url}: HTTP {}", answer.status),
                http: Some(answer.status),
                retry: answer.status >= 500 || answer.status == 429,
                refused: false,
            });
        }
        let data = answer.read(limit + 1).map_err(broken)?;
        if data.len() as u64 > limit {
            return Err(failed(format!(
                "downloading {name}: larger than {limit} bytes"
            )));
        }
        Ok(data)
    }
}

fn hex_sha256(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The digest that a checksums file ("<hex>  <name>" lines) lists for `name`.
fn expected_sha256(sums: &[u8], name: &str) -> Result<String, String> {
    for line in String::from_utf8_lossy(sums).lines() {
        let mut fields = line.split_whitespace();
        let (Some(digest), Some(file), None) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        if file.strip_prefix('*').unwrap_or(file) == name {
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("checksums file has an invalid digest for {name}"));
            }
            return Ok(digest.to_ascii_lowercase());
        }
    }
    Err(format!("checksums file does not list {name}"))
}

/// The ytrack executable in a release archive, refused when it is larger than `max`.
fn extract(archive: &[u8], name: &str, max: u64) -> Result<Vec<u8>, String> {
    let reading = |e: &dyn std::fmt::Display| format!("reading {name}: {e}");
    let read = |from: &mut dyn Read| {
        let mut data = vec![];
        let read = from.take(max + 1).read_to_end(&mut data);
        read.map_err(|e| reading(&e))?;
        if data.len() as u64 > max {
            return Err("binary in the archive is too large".into());
        }
        Ok(data)
    };
    // Windows releases are zip files, the others tar files; each build reads only its own.
    #[cfg(any(windows, test))]
    if name.ends_with(".zip") {
        let mut zip =
            zip::ZipArchive::new(std::io::Cursor::new(archive)).map_err(|e| reading(&e))?;
        for i in 0..zip.len() {
            let mut file = zip.by_index(i).map_err(|e| reading(&e))?;
            let path = file.name().map_err(|e| reading(&e))?.into_owned();
            if !file.is_dir() && path.rsplit('/').next() == Some("ytrack.exe") {
                return read(&mut file);
            }
        }
        return Err(format!("{name} does not contain ytrack.exe"));
    }
    #[cfg(any(not(windows), test))]
    {
        let mut tar = tar::Archive::new(flate2::read::MultiGzDecoder::new(archive));
        for entry in tar.entries().map_err(|e| reading(&e))? {
            let mut entry = entry.map_err(|e| reading(&e))?;
            let ours = entry.path_bytes().rsplit(|b| *b == b'/').next() == Some(b"ytrack");
            if ours && entry.header().entry_type().is_file() {
                return read(&mut entry);
            }
        }
    }
    Err(format!("{name} does not contain ytrack"))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn tar_gz(files: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(GzEncoder::new(vec![], Compression::fast()));
        for (name, kind, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_size(data.len() as u64);
            h.set_link_name("elsewhere").unwrap();
            h.set_cksum();
            tar.append_data(&mut h, name, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn given_an_archive_it_takes_the_first_regular_file_called_ytrack() {
        use tar::EntryType::{Directory, Regular, Symlink};
        let gz = tar_gz(&[
            ("completions/ytrack.bash", Regular, b"no"),
            ("ytrack", Symlink, b""),
            ("a/ytrack", Directory, b""),
            ("dist/ytrack", Regular, b"yes"),
            ("ytrack", Regular, b"late"),
        ]);
        assert_eq!(extract(&gz, "a.tar.gz", 100), Ok(b"yes".to_vec()));
        assert_eq!(
            extract(&gz, "a.tar.gz", 2),
            Err("binary in the archive is too large".into())
        );
        assert_eq!(
            extract(&tar_gz(&[("x", Regular, b"")]), "a.tar.gz", 100),
            Err("a.tar.gz does not contain ytrack".into())
        );
        assert!(extract(b"junk", "a.tar.gz", 100).is_err());
        assert!(extract(&gz[..gz.len() / 2], "a.tar.gz", 100).is_err());
    }

    #[test]
    fn given_a_windows_archive_it_takes_ytrack_exe() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in [("LICENSE", "MIT"), ("ytrack", "no"), ("ytrack.exe", "yes")] {
            zip.start_file(name, options).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let zip = zip.finish().unwrap().into_inner();
        assert_eq!(extract(&zip, "a.zip", 100), Ok(b"yes".to_vec()));
    }

    #[test]
    fn given_a_checksums_file_it_reads_only_an_exact_name_and_a_whole_digest() {
        let digest = "AB".repeat(32);
        let sums = format!("{digest}  other\n{digest} *a.tar.gz\nabc  short\n{digest}  a b\n");
        let find = |name| expected_sha256(sums.as_bytes(), name);
        assert_eq!(find("a.tar.gz"), Ok(digest.to_lowercase()));
        assert_eq!(
            find("short"),
            Err("checksums file has an invalid digest for short".into())
        );
        assert_eq!(
            find("tar.gz"),
            Err("checksums file does not list tar.gz".into())
        );
    }

    #[test]
    fn given_a_platform_the_archive_has_gos_name() {
        assert_eq!(
            archive_name("0.11.0", ("darwin", "arm64")),
            "ytrack_0.11.0_darwin_arm64.tar.gz"
        );
        assert_eq!(
            archive_name("0.11.0", ("windows", "amd64")),
            "ytrack_0.11.0_windows_amd64.zip"
        );
    }
}
