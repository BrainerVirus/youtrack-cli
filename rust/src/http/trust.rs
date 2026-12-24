//! Which servers are trusted where certificates are read from files, by the rules of Go's
//! x509.Verify.
//!
//! rustls keeps only the name and the key of a trusted certificate, so it accepts one that has
//! expired, is not a CA or is meant for something else. Go checks every certificate of a chain, the
//! trusted one too. Here a chain has to pass Go's checks and then rustls's.

use std::path::PathBuf;
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::kx_group;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};

use super::x509::{Certificate, names_allowed};
use crate::config::env;

/// How many certificates Go tries as an issuer before it gives up on a chain.
const TRIES: u32 = 100;

/// The SHA-256 of public keys, with their algorithm, that Go never trusts.
const DISTRUSTED: &[&str] = &[
    "ebed6475c2c2d80fcb199f3fe8dd6e6b3ce60b77eb15d4e42c3dec0c6f5b5105",
    "49dd353dc2b919a3770645117d0e60c16115e7d1bc259eefe734b00ea434fe5f",
    "e0254c7fcdc265e2f0f8a428dabb75ab4ae039b4872d62f5ee57f0877d5a8a41",
    "5c0660a2b164910d8ff589c18e14552e9e0ec237dcefe2cb736d41a4811f81a0",
    "43bffa19d6ef651451f6841e019931e96f6f2eaeff28ab4b6f1ce4576de2717b",
    "63ecefee431d49523bc1136c4e72d0206a477086caf606cd5cf025686c109cf8",
    "ec4ffa1ad0ac88081314b7aaffef6a91f97cd57291bb5ba686c5415f5eb4f6b6",
    "92c063d67e8f14db71d288e11266ffdaf69cbf115f7bab14f3bc2f68d25e0e30",
];

/// The trusted certificates.
#[derive(Debug, Default)]
struct Store {
    /// Those of the one file.
    file: Vec<CertificateDer<'static>>,
    /// Read only for a server that the file does not decide about: most systems have the same
    /// certificates in both places.
    dirs: Vec<PathBuf>,
}

impl Store {
    /// The first of `files` that can be read and all `dirs`, or those named instead.
    fn at(file: &str, dir: &str, files: &[&str], dirs: &[&str]) -> Store {
        let files = if file.is_empty() { files } else { &[file] };
        let text = files.iter().find_map(|f| std::fs::read(f).ok());
        Store {
            file: certificates(&text.unwrap_or_default()),
            dirs: if dir.is_empty() {
                dirs.iter().map(PathBuf::from).collect()
            } else {
                std::env::split_paths(dir).collect()
            },
        }
    }

    /// The places Go looks in. As there, $SSL_CERT_FILE replaces only the system's file, and
    /// $SSL_CERT_DIR only its directories.
    fn system() -> Store {
        let (files, dirs): (&[&str], &[&str]) = if cfg!(any(windows, target_vendor = "apple")) {
            (&[], &[])
        } else {
            (
                &[
                    "/etc/ssl/certs/ca-certificates.crt",
                    "/etc/pki/tls/certs/ca-bundle.crt",
                    "/etc/ssl/ca-bundle.pem",
                    "/etc/pki/tls/cacert.pem",
                    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
                    "/etc/ssl/cert.pem",
                ],
                &["/etc/ssl/certs", "/etc/pki/tls/certs"],
            )
        };
        Store::at(&env("SSL_CERT_FILE"), &env("SSL_CERT_DIR"), files, dirs)
    }

    fn in_dirs(&self) -> Vec<CertificateDer<'static>> {
        // A link to a file of the same directory names a certificate that is read anyway.
        let double =
            |f: &PathBuf| std::fs::read_link(f).is_ok_and(|to| to.components().count() == 1);
        self.dirs
            .iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flatten()
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|f| !double(f))
            .filter_map(|f| std::fs::read(f).ok())
            .flat_map(|text| certificates(&text))
            .collect()
    }
}

fn certificates(pem: &[u8]) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(pem)
        .filter_map(Result::ok)
        .collect()
}

/// Accepts the servers that Go accepts, except for what rustls refuses. It does not ask rustls about
/// a certificate that is trusted itself, nor about what rustls refuses without looking at it: a
/// server's certificate that is a CA, as self-hosted servers often have, and `beyond_rustls`.
#[derive(Debug)]
struct Trust {
    store: Store,
    provider: Arc<CryptoProvider>,
    distrusted: &'static [&'static str],
}

impl Trust {
    fn system(provider: Arc<CryptoProvider>) -> Trust {
        Trust {
            store: Store::system(),
            provider,
            distrusted: DISTRUSTED,
        }
    }

    /// Whether the key of `by` made the signature of `child`.
    fn signed(&self, by: &Certificate, child: &Certificate) -> bool {
        let known = self.provider.signature_verification_algorithms.all;
        known.iter().any(|a| {
            a.signature_alg_id().as_ref() == child.algorithm
                && a.public_key_alg_id().as_ref() == by.key_algorithm
                && a.verify_signature(by.key, child.signed, child.signature)
                    .is_ok()
        })
    }
}

/// Whether an ECDSA key is a point of its curve, which only those who compute with it find out: here
/// a key exchange. The two curves are those that certificates for servers use.
fn on_curve(key: &Certificate) -> bool {
    const ECDSA: &[u8] = &[6, 7, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1];
    let curve = match key.key.len() {
        _ if !key.key_algorithm.starts_with(ECDSA) => return true,
        65 => kx_group::SECP256R1,
        97 => kx_group::SECP384R1,
        _ => return true,
    };
    curve.start().is_ok_and(|own| own.complete(key.key).is_ok())
}

/// A search for a chain from a server's certificate to one of `trusted`.
struct Search<'a> {
    trust: &'a Trust,
    trusted: &'a [Certificate<'a>],
    /// The other certificates the server sent.
    sent: &'a [Certificate<'a>],
    name: &'a ServerName<'a>,
    now: UnixTime,
    tries: u32,
    /// Why the last whole chain was refused.
    why: Option<Error>,
}

impl<'a> Search<'a> {
    fn start(&mut self, own: &'a Certificate<'a>) -> bool {
        if self.trusted.iter().any(|t| t.raw == own.raw) {
            return self.accepts(&[own]);
        }
        self.climb(&mut vec![own])
    }

    /// Tries every issuer of the last certificate in `chain`, the trusted ones first.
    fn climb(&mut self, chain: &mut Vec<&'a Certificate<'a>>) -> bool {
        let Some(child) = chain.last().copied() else {
            return false;
        };
        for (pool, trusted) in [(self.trusted, true), (self.sent, false)] {
            let mut issuers: Vec<_> = pool.iter().filter(|c| c.subject == child.issuer).collect();
            issuers.sort_by_key(|c| c.likeness(child));
            for issuer in issuers {
                if self.tries == 0 {
                    return false;
                }
                self.tries -= 1;
                let good = !issuer.is_in(chain)
                    && issuer.may_issue(trusted)
                    && !issuer.unhandled
                    && issuer.is_current(self.now)
                    && issuer.may_be_above(chain.len() - 1)
                    && self.trust.signed(issuer, child);
                if !good {
                    continue;
                }
                chain.push(issuer);
                let found = if trusted {
                    self.accepts(chain)
                } else {
                    self.climb(chain)
                };
                chain.pop();
                if found {
                    return true;
                }
            }
        }
        false
    }

    /// The checks of a whole chain.
    fn accepts(&mut self, chain: &[&Certificate]) -> bool {
        let done = self.check(chain);
        done.map_err(|why| self.why = Some(why)).is_ok()
    }

    fn check(&self, chain: &[&Certificate]) -> Result<(), Error> {
        let [own, above @ ..] = chain else {
            return Err(CertificateError::UnknownIssuer.into());
        };
        // Policies are not followed: a chain in which they could matter is refused. Those of the
        // trusted certificate do not count.
        if chain[..above.len()].iter().any(|c| c.policy) {
            return Err(Error::General("unsupported certificate policy".into()));
        }
        if !chain.iter().all(|c| c.for_servers) {
            return Err(CertificateError::InvalidPurpose.into());
        }
        if !names_allowed(chain) {
            return Err(CertificateError::NotValidForName.into());
        }
        let hash = |c: &Certificate| -> String {
            let sum = Sha256::digest(c.key_info);
            sum.iter().map(|b| format!("{b:02x}")).collect()
        };
        if chain
            .iter()
            .any(|c| self.trust.distrusted.contains(&&*hash(c)))
        {
            return Err(CertificateError::UnknownIssuer.into());
        }
        let known = !own.is_ca() && !chain.iter().any(|c| c.beyond_rustls);
        let Some((root, between)) = above.split_last().filter(|_| known) else {
            return Ok(());
        };
        // Only this chain, so that rustls cannot find one that was not checked here.
        let mut roots = RootCertStore::empty();
        roots.add(root.raw.into())?;
        let provider = self.trust.provider.clone();
        let between: Vec<CertificateDer> = between.iter().map(|c| c.raw.into()).collect();
        let refused = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|e| Error::General(e.to_string()))?
            .verify_server_cert(&own.raw.into(), &between, self.name, &[], self.now)
            .err();
        match refused {
            // The last thing rustls checks, and Go's rules allow more names: `*.local` for one.
            Some(Error::InvalidCertificate(CertificateError::NotValidForNameContext {
                ..
            })) => Ok(()),
            Some(why) => Err(why),
            None => Ok(()),
        }
    }
}

impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        own: &CertificateDer,
        others: &[CertificateDer],
        name: &ServerName,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // Go refuses the whole chain for one certificate it cannot parse, even one of no use.
        let malformed = || Error::from(CertificateError::BadEncoding);
        let server = Certificate::read(own).ok_or_else(malformed)?;
        let sent: Option<Vec<_>> = others
            .iter()
            .map(|c| Certificate::read(c).filter(on_curve))
            .collect();
        let sent = sent.ok_or_else(malformed)?;
        if server.unhandled {
            return Err(CertificateError::UnhandledCriticalExtension.into());
        }
        if now < server.from {
            return Err(CertificateError::NotValidYetContext {
                time: now,
                not_before: server.from,
            }
            .into());
        }
        if now >= server.to {
            return Err(CertificateError::ExpiredContext {
                time: now,
                not_after: server.to,
            }
            .into());
        }
        if !server.is_for(name) {
            return Err(CertificateError::NotValidForNameContext {
                expected: name.to_owned(),
                presented: server.hosts(),
            }
            .into());
        }
        let mut why = None;
        let mut find = |trusted: &[CertificateDer]| {
            let trusted: Vec<_> = trusted
                .iter()
                .filter_map(|c| Certificate::read(c))
                .collect();
            let mut search = Search {
                trust: self,
                trusted: &trusted,
                sent: &sent,
                name,
                now,
                tries: TRIES,
                why: None,
            };
            let found = search.start(&server);
            why = why.take().or(search.why);
            found
        };
        if find(&self.store.file) || find(&self.store.in_dirs()) {
            return Ok(ServerCertVerified::assertion());
        }
        Err(why.unwrap_or(CertificateError::UnknownIssuer.into()))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls12_signature(&self.provider, message, cert, signed)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls13_signature(&self.provider, message, cert, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Whether the server has the key of its certificate. rustls reads the whole certificate for the key,
/// and so refuses what is `beyond_rustls` here again: for those only the key is used.
fn tls12_signature(
    provider: &CryptoProvider,
    message: &[u8],
    cert: &CertificateDer,
    signed: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    let known = &provider.signature_verification_algorithms;
    let Some(server) = Certificate::read(cert).filter(|c| c.beyond_rustls) else {
        return rustls::crypto::verify_tls12_signature(message, cert, signed, known);
    };
    // As rustls does it, which has no function for this with a key.
    let of_scheme = known.mapping.iter().filter(|(s, _)| *s == signed.scheme);
    let good = of_scheme.flat_map(|(_, all)| all.iter()).any(|a| {
        a.public_key_alg_id().as_ref() == server.key_algorithm
            && a.verify_signature(server.key, message, signed.signature())
                .is_ok()
    });
    good.then(HandshakeSignatureValid::assertion)
        .ok_or(CertificateError::BadSignature.into())
}

fn tls13_signature(
    provider: &CryptoProvider,
    message: &[u8],
    cert: &CertificateDer,
    signed: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    let known = &provider.signature_verification_algorithms;
    match Certificate::read(cert).filter(|c| c.beyond_rustls) {
        Some(server) => {
            let key = server.key_info.into();
            rustls::crypto::verify_tls13_signature_with_raw_key(message, &key, signed, known)
        }
        None => rustls::crypto::verify_tls13_signature(message, cert, signed, known),
    }
}

/// What decides whether a server is trusted: this system, or else the certificates in files.
pub fn verifier(
    in_files: bool,
    provider: Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>, Error> {
    #[cfg(any(windows, target_vendor = "apple"))]
    if !in_files {
        return Ok(Arc::new(system::System::new(provider)?));
    }
    let _ = in_files;
    Ok(Arc::new(Trust::system(provider)))
}

#[cfg(any(windows, target_vendor = "apple"))]
mod system {
    use super::*;

    /// The system's own verifier, with the signatures checked here.
    #[derive(Debug)]
    pub struct System {
        verifier: rustls_platform_verifier::Verifier,
        provider: Arc<CryptoProvider>,
    }

    impl System {
        pub fn new(provider: Arc<CryptoProvider>) -> Result<System, Error> {
            Ok(System {
                verifier: rustls_platform_verifier::Verifier::new(provider.clone())?,
                provider,
            })
        }
    }

    impl ServerCertVerifier for System {
        fn verify_server_cert(
            &self,
            own: &CertificateDer,
            others: &[CertificateDer],
            name: &ServerName,
            ocsp: &[u8],
            now: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            self.verifier
                .verify_server_cert(own, others, name, ocsp, now)
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer,
            signed: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            tls12_signature(&self.provider, message, cert, signed)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer,
            signed: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            tls13_signature(&self.provider, message, cert, signed)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.verifier.supported_verify_schemes()
        }
    }
}

#[cfg(test)]
mod tests;
