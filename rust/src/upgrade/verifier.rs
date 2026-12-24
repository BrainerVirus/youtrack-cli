//! Release signatures. `Verifier` is the seam; `Sigstore` is what every build ships with.

use std::fmt::Display;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use sigstore_trust_root::TrustedRoot;
use sigstore_tuf::transport::FetchFuture;
use sigstore_tuf::{FileStore, MetadataStore, Repository, Updater};
use sigstore_types::Bundle;
use sigstore_verify::{IdentityMatcher, VerificationPolicy};

use super::release::REPO;
use super::web::{Http, Request, Web, WebError};
use crate::config::env_os;

const FAILED: &str = "signature verification failed";
const ISSUER: &str = "https://token.actions.githubusercontent.com";
const TUF: &str = "https://tuf-repo-cdn.sigstore.dev";
/// Where the chain of Sigstore's root keys starts. It is never trusted alone: the current keys
/// always come from the repository.
const BOOTSTRAP: &[u8] = include_bytes!("../../assets/sigstore-tuf-root.json");
/// Bounds one file of the repository, and all of them.
const FILE_TIMEOUT: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub trait Verifier {
    /// Succeeds only when `bundle` is a Sigstore signature of exactly these `artifact` bytes by
    /// this repository's release workflow, run for the release `tag`. The error says what failed
    /// and starts with "signature verification failed".
    fn verify(&self, bundle: &[u8], artifact: &[u8], tag: &str) -> Result<(), String>;
}

fn now() -> Timestamp {
    #[cfg(ytrack_test_clock)]
    return env!("YTRACK_TEST_CLOCK").parse().unwrap_or_default();
    #[cfg(not(ytrack_test_clock))]
    Timestamp::now()
}

/// The verifier this build carries.
#[cfg(not(ytrack_test_verifier))]
pub fn built_in(version: &str) -> impl Verifier {
    Sigstore {
        web: Arc::new(Web::new(version, FILE_TIMEOUT, Some(TIMEOUT))),
        cache: cache_dir(),
        now,
    }
}

/// Checks against Sigstore's public instance, with its current keys.
#[cfg_attr(ytrack_test_verifier, allow(dead_code))]
struct Sigstore {
    web: Arc<dyn Http>,
    cache: Option<PathBuf>,
    now: fn() -> Timestamp,
}

impl Verifier for Sigstore {
    fn verify(&self, bundle: &[u8], artifact: &[u8], tag: &str) -> Result<(), String> {
        let store = self.cache.clone().map(FileStore::new);
        let repository = TufRepository(self.web.clone());
        let root = trusted_root(repository, BOOTSTRAP, store, (self.now)())?;
        check(&root, bundle, artifact, tag)
    }
}

fn check(root: &TrustedRoot, bundle: &[u8], artifact: &[u8], tag: &str) -> Result<(), String> {
    let invalid = |e: &dyn Display| format!("{FAILED}: invalid bundle: {e}");
    let bundle = std::str::from_utf8(bundle).map_err(|e| invalid(&e))?;
    let bundle = Bundle::from_json(bundle).map_err(|e| invalid(&chain(&e)))?;
    // The exact tag, so a signature of another release cannot stand in for this one.
    let signer = format!("https://github.com/{REPO}/.github/workflows/release.yml@refs/tags/{tag}");
    let policy = VerificationPolicy::new(IdentityMatcher::Uri(signer), ISSUER);
    let done = sigstore_verify::verify(artifact, &bundle, &policy, root)
        .map_err(|e| format!("{FAILED}: {}", chain(&e)))?;
    // The policy asks for each of these; an upgrade must not depend on the crate's defaults.
    let whole = done.certificate_verified()
        && done.sct_verified()
        && done.tlog_verified()
        && done.identity_policy_checked();
    if !whole {
        return Err(format!("{FAILED}: a check was skipped"));
    }
    Ok(())
}

/// Sigstore's current keys, through every step of the TUF client workflow starting at `bootstrap`.
/// `store` remembers verified metadata, so an older copy of it is refused later. Whatever goes
/// wrong is an error: there is no older or built-in set of keys to fall back to.
fn trusted_root(
    repository: impl Repository + 'static,
    bootstrap: &[u8],
    store: Option<impl MetadataStore + 'static>,
    now: Timestamp,
) -> Result<TrustedRoot, String> {
    let failed = |why: String| {
        format!(
            "{FAILED}: cannot fetch the Sigstore trusted root from its TUF repository ({TUF}); \
             behind a proxy, set HTTPS_PROXY: {why}"
        )
    };
    let fetched = (|| {
        let mut tuf = Updater::new(repository, bootstrap)?;
        if let Some(store) = store {
            tuf = tuf.with_store(store);
        }
        ready(tuf.refresh(now))?;
        ready(tuf.get_target("trusted_root.json", now))
    })();
    let json = fetched.map_err(|e: sigstore_tuf::Error| failed(chain(&e)))?;
    let json = std::str::from_utf8(&json).map_err(|e| failed(e.to_string()))?;
    TrustedRoot::from_json(json).map_err(|e| failed(chain(&e)))
}

/// Runs a future that never waits: `TufRepository` answers before it returns one. This keeps an
/// async runtime out of ytrack.
fn ready<T>(future: impl Future<Output = sigstore_tuf::Result<T>>) -> sigstore_tuf::Result<T> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(done) => done,
        std::task::Poll::Pending => Err(sigstore_tuf::Error::transport("the request never ended")),
    }
}

/// An error and its causes, which the Sigstore crates keep apart.
fn chain(e: &dyn std::error::Error) -> String {
    let causes = std::iter::successors(Some(e), |e| e.source());
    causes.map(|e| e.to_string()).collect::<Vec<_>>().join(": ")
}

/// Next to the Go build's cache, not in it: both keep root.json and timestamp.json, but this crate
/// adds a root history that Go's client does not know, and either must work whatever the other did.
fn cache_dir() -> Option<PathBuf> {
    let set = |name| {
        Some(env_os(name))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let user = if cfg!(windows) {
        set("LocalAppData")
    } else if cfg!(target_os = "macos") {
        set("HOME").map(|home| home.join("Library/Caches"))
    } else {
        set("XDG_CACHE_HOME").or_else(|| set("HOME").map(|home| home.join(".cache")))
    };
    Some(user?.join("ytrack/sigstore-trust"))
}

/// Sigstore's TUF repository over ytrack's own HTTP client.
struct TufRepository(Arc<dyn Http>);

impl TufRepository {
    fn get(&self, path: &str, max: u64) -> sigstore_tuf::Result<Option<Vec<u8>>> {
        let failed = |why: String| sigstore_tuf::Error::transport(format!("{path}: {why}"));
        let url = format!("{TUF}/{path}");
        let mut answer = self.0.send(&Request::get(&url)).map_err(|e| {
            failed(match e {
                WebError::OffHttps => "redirected off https".into(),
                WebError::Failed(why) => why,
            })
        })?;
        match found(answer.status) {
            Some(true) => {}
            Some(false) => return Ok(None),
            None => return Err(failed(format!("HTTP {}", answer.status))),
        }
        let data = answer.read(max.saturating_add(1)).map_err(failed)?;
        if data.len() as u64 > max {
            return Err(failed(format!("larger than {max} bytes")));
        }
        Ok(Some(data))
    }
}

/// Whether the repository has a file; None when the answer does not tell. A missing root version
/// ends the chain of roots (TUF specification 5.3.3), so only a plain 404, which this repository
/// gives, may say so. Some clients also take 403, as S3 answers without list permission, but a
/// proxy or firewall says that too.
fn found(status: u16) -> Option<bool> {
    match status {
        200 => Some(true),
        404 => Some(false),
        _ => None,
    }
}

impl Repository for TufRepository {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(std::future::ready(self.get(name, max)))
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(std::future::ready(
            self.get(&format!("targets/{path}"), max),
        ))
    }
}

#[cfg(all(any(ytrack_test_verifier, ytrack_test_clock), not(debug_assertions)))]
compile_error!("ytrack_test_* is for the upgrade suite; never build a release with it");

/// The end-to-end suite (test/upgrade) signs its releases with a Sigstore of its own, whose
/// certificates have no SCT, so `Sigstore` can never accept them. It builds ytrack with
/// `--cfg ytrack_test_verifier` and the path of a program that trusts that Sigstore.
#[cfg(ytrack_test_verifier)]
pub fn built_in(_version: &str) -> impl Verifier {
    TestVerifier
}

#[cfg(ytrack_test_verifier)]
struct TestVerifier;

#[cfg(ytrack_test_verifier)]
impl Verifier for TestVerifier {
    fn verify(&self, bundle: &[u8], artifact: &[u8], _tag: &str) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("{FAILED}: {e}");
        let dir = super::files::temp_dir_in(&std::env::temp_dir(), "ytrack-verify-in-")
            .map_err(failed)?;
        let (b, a) = (dir.0.join("bundle.json"), dir.0.join("artifact"));
        std::fs::write(&b, bundle).map_err(failed)?;
        std::fs::write(&a, artifact).map_err(failed)?;
        let mut cmd = std::process::Command::new(env!("YTRACK_TEST_VERIFIER"));
        cmd.arg("--bundle").arg(b).arg("--artifact").arg(a);
        let ran = super::process::run(cmd, FILE_TIMEOUT, true);
        match ran.error {
            None => Ok(()),
            Some(_) => Err(String::from_utf8_lossy(&ran.output).trim().into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use sigstore_tuf::MemoryStore;
    use sigstore_verify::crypto::KeyPair;

    use super::*;
    use crate::upgrade::download::Downloader;
    use crate::upgrade::release::{GitHub, Release, Token};
    use crate::upgrade::web::Answer;

    /// v0.10.1, signed on GitHub, and altered copies of it. See the README there.
    fn fixture(name: &str) -> Vec<u8> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../test/upgrade/testdata/");
        std::fs::read(format!("{dir}{name}")).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// A repository of files in memory; a missing one is a 404.
    #[derive(Clone, Default)]
    struct Files(HashMap<String, Vec<u8>>);

    impl Files {
        fn get(&self, name: &str, max: u64) -> FetchFuture<'_> {
            let file = self.0.get(name).cloned();
            assert!(file.as_ref().is_none_or(|f| f.len() as u64 <= max));
            Box::pin(std::future::ready(Ok(file)))
        }
    }

    impl Repository for Files {
        fn fetch_metadata<'a>(&'a self, name: &'a str, max: u64) -> FetchFuture<'a> {
            self.get(name, max)
        }

        fn fetch_target<'a>(&'a self, path: &'a str, max: u64) -> FetchFuture<'a> {
            self.get(&format!("targets/{path}"), max)
        }
    }

    const NO_STORE: Option<MemoryStore> = None;
    /// When the copy of Sigstore's repository was taken.
    const TAKEN: &str = "2026-12-24T04:00:00Z";
    const TARGET: &str = "targets/6494e21ea73fa7ee769f85f57d5a3e6a08725eae1e38c755fc3517c9e6bc0b66.trusted_root.json";

    /// Sigstore's own repository on 2026-12-24.
    fn sigstore() -> Files {
        let names = [
            "timestamp.json",
            "166.snapshot.json",
            "14.targets.json",
            TARGET,
        ];
        let read = |name: &str| (name.to_string(), fixture(&format!("tuf/{name}")));
        Files(names.map(read).into())
    }

    fn sigstore_root() -> TrustedRoot {
        trusted_root(sigstore(), BOOTSTRAP, NO_STORE, at(TAKEN)).unwrap()
    }

    /// GitHub and Sigstore's repository as files in memory, by URL.
    struct Web(HashMap<String, Vec<u8>>);

    impl Http for Web {
        fn send(&self, r: &Request) -> Result<Answer, WebError> {
            let file = self.0.get(r.url);
            let resp = ureq::http::Response::builder()
                .status(if file.is_some() { 200 } else { 404 })
                .body(ureq::Body::builder().data(file.cloned().unwrap_or_default()));
            Ok(Answer::new(resp.unwrap()))
        }
    }

    /// Downloads release `tag`, whose files are these fixtures and an archive that is not the real
    /// one, as `ytrack upgrade` does, with the verifier of a release build. Returns why it failed.
    fn download(tag: &str, bundle: &str, sums: &str, cache: Option<PathBuf>) -> String {
        let version = tag.trim_start_matches('v');
        let base = format!("https://github.com/{REPO}/releases/download/{tag}/ytrack_{version}");
        let mut files = HashMap::from([
            (
                format!("{base}_checksums.txt"),
                fixture(&format!("release/{sums}.txt")),
            ),
            (
                format!("{base}_checksums.txt.sigstore.json"),
                fixture(&format!("release/{bundle}.json")),
            ),
        ]);
        let (os, arch) = crate::upgrade::download::platform();
        let ext = if os == "windows" { "zip" } else { "tar.gz" };
        files.insert(format!("{base}_{os}_{arch}.{ext}"), b"another".to_vec());
        for (name, data) in sigstore().0 {
            files.insert(format!("{TUF}/{name}"), data);
        }
        let web = Arc::new(Web(files.clone()));
        let verifier = Sigstore {
            web,
            cache,
            now: || TAKEN.parse().unwrap(),
        };
        let github = GitHub {
            web: Box::new(Web(files)),
            token: Token::Env,
        };
        let downloader = Downloader {
            github: &github,
            verifier: &verifier,
            notice: |_| {},
            listed: std::cell::RefCell::new(None),
        };
        let failed = downloader.binary(&Release::named(tag)).unwrap_err();
        assert!(failed.refused, "{}", failed.msg);
        failed.msg
    }

    #[test]
    fn given_a_download_only_the_real_signature_for_its_tag_leads_to_the_archive() {
        let dir = crate::upgrade::files::temp_dir_in(&std::env::temp_dir(), "ytrack-test-");
        let dir = dir.unwrap();
        let why = download("v0.10.1", "good", "good", Some(dir.0.clone()));
        assert!(why.contains("checksum mismatch"), "{why}");
        assert!(dir.0.join("timestamp.json").exists(), "nothing remembered");

        let refused = "_checksums.txt: signature verification failed: ";
        for (tag, bundle, sums) in [
            ("v0.10.0", "good", "good"),
            ("v0.10.1", "good", "altered"),
            ("v0.10.1", "bad-signature", "good"),
            ("v0.10.1", "other-signer", "other"),
        ] {
            let why = download(tag, bundle, sums, None);
            assert!(why.contains(refused), "{tag} {bundle} {sums}: {why}");
        }
    }

    #[test]
    fn given_the_real_v0_10_1_release_it_accepts_the_signature() {
        let (bundle, sums) = (fixture("release/good.json"), fixture("release/good.txt"));
        assert_eq!(check(&sigstore_root(), &bundle, &sums, "v0.10.1"), Ok(()));
    }

    #[test]
    fn given_an_altered_release_it_refuses() {
        let root = sigstore_root();
        let refused = |bundle: &str, sums: &str, tag: &str| {
            let (bundle, sums) = (
                fixture(&format!("release/{bundle}.json")),
                fixture(&format!("release/{sums}.txt")),
            );
            let why = check(&root, &bundle, &sums, tag).unwrap_err();
            assert!(why.starts_with("signature verification failed: "), "{why}");
            why
        };
        for bundle in [
            "bad-signature",
            "bad-certificate",
            "bad-digest",
            "bad-log-entry",
            "no-log-entry",
            "no-log-proof",
            "no-timestamp",
            "empty",
            "garbage",
        ] {
            refused(bundle, "good", "v0.10.1");
        }
        refused("good", "altered", "v0.10.1");
        for tag in ["v0.10.0", "v0.10.1-rc.1", "0.10.1", "v0.10.11", ""] {
            let why = refused("good", "good", tag);
            assert!(why.contains("release.yml@refs/tags/v0.10.1"), "{why}");
        }
        let why = refused("other-signer", "other", "v0.10.1");
        assert!(why.contains("identity"), "{why}");
    }

    #[test]
    fn given_sigstores_real_repository_altered_or_too_old_it_refuses() {
        let refused = |files: Files, now: &str| {
            trusted_root(files, BOOTSTRAP, NO_STORE, at(now)).unwrap_err()
        };
        assert!(refused(sigstore(), "2026-12-31T00:00:00Z").contains("timestamp metadata expired"));
        for name in sigstore().0.keys() {
            let mut files = sigstore();
            let data = files.0.get_mut(name).unwrap();
            // A digit of a version, length, hash or key, whichever comes last.
            let at = data.iter().rposition(|b| (b'1'..b'8').contains(b)).unwrap();
            data[at] += 1;
            refused(files, TAKEN);
            let mut files = sigstore();
            files.0.remove(name);
            assert!(refused(files, TAKEN).contains("not found"), "{name}");
        }
    }

    /// A TUF repository with one key for all roles, to make states Sigstore's never was in.
    struct Maker(KeyPair, &'static str);

    impl Maker {
        fn new(key_id: &'static str) -> Maker {
            Maker(KeyPair::generate_ecdsa_p256().unwrap(), key_id)
        }

        fn signature(&self, signed: &Value) -> Value {
            // serde_json sorts keys. TUF's canonical JSON also does, but leaves line breaks raw.
            let canonical = signed.to_string().replace("\\n", "\n");
            let sig = self.0.sign(canonical.as_bytes()).unwrap();
            let sig: String = sig.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
            json!({"keyid": self.1, "sig": sig})
        }

        fn signed(&self, role: &str, version: u64, expires: &str, more: Value) -> Vec<u8> {
            let mut signed = json!({
                "_type": role, "spec_version": "1.0", "version": version, "expires": expires,
            });
            let more = more.as_object().unwrap().clone();
            signed.as_object_mut().unwrap().extend(more);
            let all = json!({"signed": signed, "signatures": [self.signature(&signed)]});
            all.to_string().into_bytes()
        }

        fn root(&self, version: u64, expires: &str) -> Vec<u8> {
            let role = json!({"keyids": [self.1], "threshold": 1});
            let key = self.0.public_key_der().unwrap().to_pem().replace('\r', "");
            let more = json!({
                "consistent_snapshot": true,
                "keys": {self.1: {
                    "keytype": "ecdsa", "scheme": "ecdsa-sha2-nistp256", "keyval": {"public": key},
                }},
                "roles": {"root": role, "timestamp": role, "snapshot": role, "targets": role},
            });
            self.signed("root", version, expires, more)
        }

        /// The repository at a version of its timestamp, snapshot and targets.
        fn files(&self, version: u64, expires: &str) -> Files {
            let target = fixture(&format!("tuf/{TARGET}"));
            let hash: String = Sha256::digest(&target)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let targets = json!({"targets": {"trusted_root.json": {
                "length": target.len(), "hashes": {"sha256": hash},
            }}});
            let pin = |name: &str| json!({"meta": {name: {"version": version}}});
            let role = |name, more| self.signed(name, version, expires, more);
            Files(HashMap::from([
                (
                    "timestamp.json".into(),
                    role("timestamp", pin("snapshot.json")),
                ),
                (
                    format!("{version}.snapshot.json"),
                    role("snapshot", pin("targets.json")),
                ),
                (format!("{version}.targets.json"), role("targets", targets)),
                (format!("targets/{hash}.trusted_root.json"), target),
            ]))
        }
    }

    const NOW: &str = "2030-01-01T00:00:00Z";
    const LATER: &str = "2030-02-01T00:00:00Z";
    const EARLIER: &str = "2029-12-01T00:00:00Z";

    #[test]
    fn given_older_metadata_than_the_last_run_saw_it_refuses() {
        let maker = Maker::new("k");
        let root = maker.root(1, LATER);
        let store = Arc::new(MemoryStore::new());
        let fetch = |version| {
            let files = maker.files(version, LATER);
            trusted_root(files, &root, Some(store.clone()), at(NOW)).map(|_| ())
        };
        assert_eq!(fetch(2), Ok(()));
        assert_eq!(fetch(2), Ok(()), "unchanged");
        let why = fetch(1).unwrap_err();
        assert!(why.contains("rollback detected for timestamp"), "{why}");
        assert_eq!(fetch(3), Ok(()));
    }

    #[test]
    fn given_expired_metadata_it_refuses_also_when_it_is_cached() {
        let maker = Maker::new("k");
        let fetch = |root: &[u8], files| {
            trusted_root(files, root, NO_STORE, at(NOW))
                .map(|_| ())
                .unwrap_err()
        };
        let why = fetch(&maker.root(1, EARLIER), maker.files(1, LATER));
        assert!(why.contains("root metadata expired"), "{why}");
        let why = fetch(&maker.root(1, LATER), maker.files(1, EARLIER));
        assert!(why.contains("timestamp metadata expired"), "{why}");

        // A mirror that keeps serving yesterday's files to a client that has seen them.
        let store = Arc::new(MemoryStore::new());
        let root = maker.root(1, "2031-01-01T00:00:00Z");
        let fetch = |now| trusted_root(maker.files(1, LATER), &root, Some(store.clone()), at(now));
        assert!(fetch(NOW).is_ok());
        let why = fetch("2030-02-02T00:00:00Z").map(|_| ()).unwrap_err();
        assert!(why.contains("timestamp metadata expired"), "{why}");
    }

    #[test]
    fn given_metadata_signed_by_another_key_it_refuses() {
        let (maker, thief) = (Maker::new("k"), Maker::new("k"));
        let root = maker.root(1, LATER);
        let refused = |files| {
            let done = trusted_root(files, &root, NO_STORE, at(NOW));
            done.map(|_| ()).unwrap_err()
        };
        let why = refused(thief.files(1, LATER));
        assert!(
            why.contains("threshold not met for role timestamp"),
            "{why}"
        );

        let mut files = maker.files(1, LATER);
        files.0.insert("2.root.json".into(), thief.root(2, LATER));
        let why = refused(files);
        assert!(why.contains("threshold not met for role root"), "{why}");
    }

    #[test]
    fn given_a_newer_root_it_follows_the_chain_to_its_key() {
        let (old, new) = (Maker::new("old"), Maker::new("new"));
        let mut files = new.files(1, LATER);
        // Version 2 names the new key and carries both signatures.
        let mut root: Value = serde_json::from_slice(&new.root(2, LATER)).unwrap();
        let by_old = old.signature(&root["signed"]);
        root["signatures"].as_array_mut().unwrap().push(by_old);
        files
            .0
            .insert("2.root.json".into(), root.to_string().into_bytes());
        // The bootstrap root may be long expired; only the last one counts.
        let done = trusted_root(files, &old.root(1, EARLIER), NO_STORE, at(NOW));
        assert_eq!(done.map(|_| ()), Ok(()));
    }

    #[test]
    fn given_an_unreachable_repository_it_refuses_and_names_it() {
        struct Down;
        impl Repository for Down {
            fn fetch_metadata<'a>(&'a self, _: &'a str, _: u64) -> FetchFuture<'a> {
                let down = sigstore_tuf::Error::transport("no such host");
                Box::pin(std::future::ready(Err(down)))
            }
            fn fetch_target<'a>(&'a self, name: &'a str, max: u64) -> FetchFuture<'a> {
                self.fetch_metadata(name, max)
            }
        }
        // Also with everything needed in the cache.
        let store = Arc::new(MemoryStore::new());
        let cached = trusted_root(sigstore(), BOOTSTRAP, Some(store.clone()), at(TAKEN));
        assert!(cached.is_ok());
        let why = trusted_root(Down, BOOTSTRAP, Some(store), at(TAKEN));
        assert_eq!(
            why.map(|_| ()).unwrap_err(),
            "signature verification failed: cannot fetch the Sigstore trusted root from its TUF \
             repository (https://tuf-repo-cdn.sigstore.dev); behind a proxy, set HTTPS_PROXY: \
             transport error: no such host"
        );
    }

    #[test]
    fn given_an_http_status_only_404_means_missing() {
        assert_eq!((found(200), found(404)), (Some(true), Some(false)));
        for status in [204, 301, 403, 407, 429, 500, 503] {
            assert_eq!(found(status), None, "{status}");
        }
    }
}
