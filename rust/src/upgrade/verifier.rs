//! The seam for release signatures: whatever checks them stands behind `Verifier`.

pub trait Verifier {
    /// Succeeds only when `bundle` is a Sigstore signature of exactly these `artifact` bytes by
    /// this repository's release workflow, run for the release `tag`. The error says what failed
    /// and starts with "signature verification failed".
    fn verify(&self, bundle: &[u8], artifact: &[u8], tag: &str) -> Result<(), String>;
}

/// The verifier this build carries. Without one it installs no release at all.
#[cfg(not(ytrack_test_verifier))]
pub fn built_in() -> Option<&'static dyn Verifier> {
    None
}

/// The end-to-end suite (test/upgrade) signs its releases with a Sigstore of its own. It builds
/// ytrack with `--cfg ytrack_test_verifier` and the path of a program that trusts it.
#[cfg(ytrack_test_verifier)]
pub fn built_in() -> Option<&'static dyn Verifier> {
    Some(&TestVerifier)
}

#[cfg(ytrack_test_verifier)]
struct TestVerifier;

#[cfg(ytrack_test_verifier)]
impl Verifier for TestVerifier {
    fn verify(&self, bundle: &[u8], artifact: &[u8], _tag: &str) -> Result<(), String> {
        let failed = |e: String| format!("signature verification failed: {e}");
        let dir = super::files::temp_dir_in(&std::env::temp_dir(), "ytrack-verify-in-")
            .map_err(|e| failed(e.to_string()))?;
        let (b, a) = (dir.0.join("bundle.json"), dir.0.join("artifact"));
        std::fs::write(&b, bundle).map_err(|e| failed(e.to_string()))?;
        std::fs::write(&a, artifact).map_err(|e| failed(e.to_string()))?;
        let mut cmd = std::process::Command::new(env!("YTRACK_TEST_VERIFIER"));
        cmd.arg("--bundle").arg(b).arg("--artifact").arg(a);
        let ran = super::process::run(cmd, std::time::Duration::from_secs(60), false);
        match ran.error {
            None => Ok(()),
            Some(_) => Err(String::from_utf8_lossy(&ran.stderr).trim().into()),
        }
    }
}
