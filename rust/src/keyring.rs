//! The OS keyring, reading and writing the same entries as the Go build (docs/design/rust-port.md).
//!
//! The entry layouts and the order of the calls follow github.com/zalando/go-keyring (MIT), which
//! the Go build uses. Errors are plain text and never hold the token.

use std::sync::mpsc;
use std::time::Duration;

const USER: &str = "token";
/// A Secret Service can hang when nothing answers its prompt; never block forever.
const TIMEOUT: Duration = Duration::from_secs(5);

fn service(host_key: &str) -> String {
    format!("ytrack:{host_key}")
}

/// The token stored for a host key, or None when there is no entry.
pub fn get(host_key: &str) -> Result<Option<String>, String> {
    let service = service(host_key);
    within(TIMEOUT, move || os::get(&service, USER))
}

/// Stores the token for a host key, replacing the one there.
pub fn set(host_key: &str, token: &str) -> Result<(), String> {
    let (service, token) = (service(host_key), token.to_string());
    within(TIMEOUT, move || os::set(&service, USER, &token))
}

/// Removes the token of a host key and says whether there was one.
pub fn delete(host_key: &str) -> Result<bool, String> {
    let service = service(host_key);
    within(TIMEOUT, move || os::delete(&service, USER))
}

/// Runs `call` on its own thread and gives up on it after `limit`.
fn within<T: Send + 'static>(
    limit: Duration,
    call: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // Nobody listens any more once the limit has passed.
        let _ = tx.send(call());
    });
    rx.recv_timeout(limit)
        .unwrap_or_else(|_| Err("timed out waiting for the OS keyring".into()))
}

#[cfg(target_os = "linux")]
mod os {
    use std::collections::HashMap;
    use std::future::poll_fn;
    use std::pin::Pin;

    use zbus::export::futures_core::Stream;
    use zbus::{Connection, DBusError, OwnedObjectPath, OwnedVariant, Proxy, Variant};

    const BUS_NAME: &str = "org.freedesktop.secrets";
    const ROOT: &str = "/org/freedesktop/secrets";
    const LOGIN: &str = "/org/freedesktop/secrets/collection/login";
    const DEFAULT: &str = "/org/freedesktop/secrets/aliases/default";
    const SERVICE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION: &str = "org.freedesktop.Secret.Collection";
    const ITEM: &str = "org.freedesktop.Secret.Item";
    const PROMPT: &str = "org.freedesktop.Secret.Prompt";

    /// Session, parameters, value and content type.
    type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

    struct Bus(Connection);

    fn text(e: zbus::Error) -> String {
        match &e {
            zbus::Error::MethodError(name, detail, _) => {
                detail.clone().unwrap_or_else(|| name.to_string())
            }
            zbus::Error::FDO(e) => e
                .description()
                .map_or_else(|| e.name().to_string(), String::from),
            // As the Go build words it.
            zbus::Error::Connection(why, address) => {
                let address = address.to_string();
                let path = address.strip_prefix("unix:path=").unwrap_or(&address);
                format!(
                    "dial unix {}: connect: {}",
                    path.split(',').next().unwrap_or_default(),
                    crate::config::os_error(why)
                )
            }
            _ => e.to_string(),
        }
    }

    impl Bus {
        async fn open() -> zbus::Result<Bus> {
            Connection::session().await.map(Bus)
        }

        async fn proxy<'a>(&self, path: &'a str, interface: &'a str) -> zbus::Result<Proxy<'a>> {
            Proxy::new(&self.0, BUS_NAME, path, interface).await
        }

        /// The login collection, or the default one on a service without it.
        async fn collection(&self) -> &'static str {
            let paths: zbus::Result<Vec<OwnedObjectPath>> = async {
                self.proxy(ROOT, SERVICE)
                    .await?
                    .get_property("Collections")
                    .await
            }
            .await;
            match paths {
                Ok(paths) if paths.iter().any(|p| p.as_str() == LOGIN) => LOGIN,
                _ => DEFAULT,
            }
        }

        async fn session(&self) -> zbus::Result<OwnedObjectPath> {
            let (_, session): (OwnedVariant, OwnedObjectPath) = self
                .proxy(ROOT, SERVICE)
                .await?
                .call("OpenSession", &("plain", Variant::from("")))
                .await?;
            Ok(session)
        }

        /// Shows the prompt the service asked for, if any, and returns the paths it unlocked.
        async fn prompt(&self, prompt: &OwnedObjectPath) -> zbus::Result<Vec<OwnedObjectPath>> {
            if prompt.as_str() == "/" {
                return Ok(vec![]);
            }
            let proxy = self.proxy(prompt.as_str(), PROMPT).await?;
            // Listening first: the answer may come before the call returns.
            let mut completed = proxy.receive_signal("Completed").await?;
            proxy.call_method("Prompt", &("",)).await?;
            let Some(signal) = poll_fn(|cx| Pin::new(&mut completed).poll_next(cx)).await else {
                return Err(zbus::Error::InvalidReply);
            };
            let (_, result): (bool, OwnedVariant) = signal.body().deserialize()?;
            // A dismissed prompt, or one that unlocks nothing, holds another type.
            Ok(Vec::<OwnedObjectPath>::try_from(result).unwrap_or_default())
        }

        async fn unlock(&self, path: &str) -> Result<(), String> {
            let wrong = || format!("failed to unlock correct collection '{path}'");
            let object = OwnedObjectPath::try_from(path).map_err(|_| wrong())?;
            let unlocked = async {
                let (mut unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = self
                    .proxy(ROOT, SERVICE)
                    .await?
                    .call("Unlock", &(vec![object],))
                    .await?;
                unlocked.extend(self.prompt(&prompt).await?);
                Ok(unlocked)
            }
            .await
            .map_err(text)?;
            // The default alias answers with the path of the collection it stands for.
            if unlocked.len() == 1 && (path == DEFAULT || unlocked[0].as_str() == path) {
                Ok(())
            } else {
                Err(wrong())
            }
        }

        async fn find(&self, service: &str, user: &str) -> Result<Option<OwnedObjectPath>, String> {
            let collection = self.collection().await;
            self.unlock(collection).await?;
            let search = HashMap::from([("username", user), ("service", service)]);
            let items: zbus::Result<Vec<OwnedObjectPath>> = async {
                self.proxy(collection, COLLECTION)
                    .await?
                    .call("SearchItems", &(search,))
                    .await
            }
            .await;
            Ok(items.map_err(text)?.into_iter().next())
        }
    }

    pub fn get(service: &str, user: &str) -> Result<Option<String>, String> {
        zbus::block_on(async {
            let bus = Bus::open().await.map_err(text)?;
            let Some(item) = bus.find(service, user).await? else {
                return Ok(None);
            };
            let session = bus.session().await.map_err(text)?;
            bus.unlock(item.as_str()).await?;
            let secret: zbus::Result<Secret> = async {
                bus.proxy(item.as_str(), ITEM)
                    .await?
                    .call("GetSecret", &(session,))
                    .await
            }
            .await;
            let (_, _, value, _) = secret.map_err(text)?;
            Ok(Some(String::from_utf8_lossy(&value).into_owned()))
        })
    }

    pub fn set(service: &str, user: &str, token: &str) -> Result<(), String> {
        zbus::block_on(async {
            let bus = Bus::open().await.map_err(text)?;
            let session = bus.session().await.map_err(text)?;
            let collection = bus.collection().await;
            bus.unlock(collection).await?;
            let properties = HashMap::from([
                (
                    "org.freedesktop.Secret.Item.Label",
                    Variant::from(format!("Password for '{user}' on '{service}'")),
                ),
                (
                    "org.freedesktop.Secret.Item.Attributes",
                    Variant::from(HashMap::from([("username", user), ("service", service)])),
                ),
            ]);
            let secret: Secret = (
                session,
                vec![],
                token.as_bytes().to_vec(),
                "text/plain; charset=utf-8".into(),
            );
            async {
                // true replaces the item with the same attributes.
                let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = bus
                    .proxy(collection, COLLECTION)
                    .await?
                    .call("CreateItem", &(properties, secret, true))
                    .await?;
                bus.prompt(&prompt).await.map(|_| ())
            }
            .await
            .map_err(text)
        })
    }

    pub fn delete(service: &str, user: &str) -> Result<bool, String> {
        zbus::block_on(async {
            let bus = Bus::open().await.map_err(text)?;
            let Some(item) = bus.find(service, user).await? else {
                return Ok(false);
            };
            async {
                let prompt: OwnedObjectPath = bus
                    .proxy(item.as_str(), ITEM)
                    .await?
                    .call("Delete", &())
                    .await?;
                bus.prompt(&prompt).await.map(|_| true)
            }
            .await
            .map_err(text)
        })
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::mac;

    /// The keychain grants access to this tool, not to ytrack, so using it as the Go build does
    /// keeps the access prompt away.
    const SECURITY: &str = "/usr/bin/security";

    pub fn get(service: &str, user: &str) -> Result<Option<String>, String> {
        mac::get(SECURITY, service, user)
    }

    pub fn set(service: &str, user: &str, token: &str) -> Result<(), String> {
        mac::set(SECURITY, service, user, token)
    }

    pub fn delete(service: &str, user: &str) -> Result<bool, String> {
        mac::delete(SECURITY, service, user)
    }
}

/// The keychain through its command-line tool. Compiled for tests on Linux too, which run it
/// against a stand-in for the tool.
#[cfg(any(target_os = "macos", all(test, unix)))]
mod mac {
    use std::io::Write;
    use std::process::{Command, Output, Stdio};

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    /// The longest line `security -i` reads whole; a longer one is split, which can hide a failure.
    const MAX_LINE: usize = 4095;

    fn failed(out: &Output) -> String {
        match out.status.code() {
            Some(code) => format!("exit status {code}"),
            None => out.status.to_string(),
        }
    }

    fn missing(out: &Output) -> bool {
        [&out.stdout, &out.stderr]
            .iter()
            .any(|b| String::from_utf8_lossy(b).contains("could not be found"))
    }

    pub fn get(security: &str, service: &str, user: &str) -> Result<Option<String>, String> {
        let out = Command::new(security)
            .args(["find-generic-password", "-s", service, "-wa", user])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            return decode(String::from_utf8_lossy(&out.stdout).trim()).map(Some);
        }
        if missing(&out) {
            return Ok(None);
        }
        Err(failed(&out))
    }

    pub fn delete(security: &str, service: &str, user: &str) -> Result<bool, String> {
        let out = Command::new(security)
            .args(["delete-generic-password", "-s", service, "-a", user])
            .output()
            .map_err(|e| e.to_string())?;
        match () {
            () if missing(&out) => Ok(false),
            () if out.status.success() => Ok(true),
            () => Err(failed(&out)),
        }
    }

    /// The command goes through standard input: arguments are visible to other processes.
    pub fn set(security: &str, service: &str, user: &str, token: &str) -> Result<(), String> {
        let line = set_line(service, user, token)?;
        let mut child = Command::new(security)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        // Taken, so that it closes and the tool sees the end of its input.
        let written = child
            .stdin
            .take()
            .map_or(Ok(()), |mut stdin| stdin.write_all(line.as_bytes()));
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        written.map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(failed(&out))
        }
    }

    pub fn set_line(service: &str, user: &str, token: &str) -> Result<String, String> {
        // Encoded because the tool prints a secret that is not plain ASCII as hex.
        let secret = format!("go-keyring-base64:{}", STANDARD.encode(token));
        let line = format!(
            "add-generic-password -U -s {} -a {} -w {}\n",
            quote(service),
            quote(user),
            quote(&secret)
        );
        if line.len() > MAX_LINE {
            return Err("data passed to Set was too big".into());
        }
        Ok(line)
    }

    fn quote(s: &str) -> String {
        let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
        if !s.is_empty() && s.chars().all(safe) {
            return s.into();
        }
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }

    /// The token in a stored value: base64, hex as older versions wrote, or as it is.
    pub fn decode(stored: &str) -> Result<String, String> {
        let bytes = if let Some(hex) = stored.strip_prefix("go-keyring-encoded:") {
            unhex(hex)
        } else if let Some(b64) = stored.strip_prefix("go-keyring-base64:") {
            STANDARD.decode(b64).ok()
        } else {
            return Ok(stored.into());
        };
        // Without the value: it is the token.
        let bytes = bytes.ok_or("the keychain entry is damaged")?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn unhex(s: &str) -> Option<Vec<u8>> {
        let digit = |b: u8| (b as char).to_digit(16);
        s.as_bytes()
            .chunks(2)
            .map(|pair| match *pair {
                [hi, lo] => u8::try_from(digit(hi)? * 16 + digit(lo)?).ok(),
                _ => None,
            })
            .collect()
    }
}

#[cfg(windows)]
mod os {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn target(service: &str, user: &str) -> Vec<u16> {
        wide(&format!("{service}:{user}"))
    }

    /// The last error, or None when it says there is no such credential.
    fn failure() -> Option<String> {
        let e = std::io::Error::last_os_error();
        (e.raw_os_error() != Some(ERROR_NOT_FOUND as i32)).then(|| crate::config::os_error(&e))
    }

    pub fn get(service: &str, user: &str) -> Result<Option<String>, String> {
        let name = target(service, user);
        let mut found: *mut CREDENTIALW = null_mut();
        // SAFETY: `name` ends in NUL and outlives the call, and `found` is a valid place for the
        // pointer it returns.
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
            return failure().map_or(Ok(None), Err);
        }
        // SAFETY: after a successful read `found` points at a credential whose blob has the size
        // it states. The blob is copied before CredFree releases it, and neither is used after.
        let blob = unsafe {
            let (at, len) = ((*found).CredentialBlob, (*found).CredentialBlobSize);
            let blob = if at.is_null() {
                vec![]
            } else {
                std::slice::from_raw_parts(at, len as usize).to_vec()
            };
            CredFree(found.cast());
            blob
        };
        Ok(Some(super::decode_blob(&blob)))
    }

    pub fn set(service: &str, user: &str, token: &str) -> Result<(), String> {
        // The limits of the Credential Manager, as the Go build checks them.
        if token.len() > 2560 || service.len() >= 512 {
            return Err("data passed to Set was too big".into());
        }
        let (mut name, mut user) = (target(service, user), wide(user));
        let mut blob = token.as_bytes().to_vec();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: user.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: every pointer in `credential` is null or points into a buffer above, which
        // outlives the call.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(failure().unwrap_or_else(|| "element not found".into()));
        }
        Ok(())
    }

    pub fn delete(service: &str, user: &str) -> Result<bool, String> {
        let name = target(service, user);
        debug_assert!(name.as_ptr() != null());
        // SAFETY: `name` ends in NUL and outlives the call.
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            return failure().map_or(Ok(false), Err);
        }
        Ok(true)
    }
}

/// The secret in a Windows credential. ytrack stores UTF-8, but cmdkey and the Credential Manager
/// store UTF-16LE: a blob is read as that when its length is even, it holds a NUL byte or is not
/// UTF-8, and it is valid UTF-16.
#[cfg(any(windows, test))]
fn decode_blob(blob: &[u8]) -> String {
    let as_utf8 = || String::from_utf8_lossy(blob).into_owned();
    if !blob.len().is_multiple_of(2) || (!blob.contains(&0) && std::str::from_utf8(blob).is_ok()) {
        return as_utf8();
    }
    let units: Vec<u16> = blob
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    String::from_utf16(&units).unwrap_or_else(|_| as_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_windows_blob_it_reads_utf8_and_utf16() {
        assert_eq!(decode_blob(b"perm-abc"), "perm-abc");
        assert_eq!(decode_blob(b"perm-ab"), "perm-ab");
        assert_eq!(decode_blob("clé".as_bytes()), "clé");
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        assert_eq!(decode_blob(&utf16("perm-abc")), "perm-abc");
        assert_eq!(decode_blob(&utf16("clé😀")), "clé😀");
        // Half a surrogate pair is not UTF-16, so the bytes stay as they are.
        assert_eq!(decode_blob(&[0x00, 0xd8]), "\0\u{fffd}");
        assert_eq!(decode_blob(b""), "");
    }

    #[test]
    fn given_a_keyring_that_never_answers_it_gives_up() {
        let started = std::time::Instant::now();
        let got = within(Duration::from_millis(50), || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert_eq!(got, Err("timed out waiting for the OS keyring".into()));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[cfg(unix)]
    mod mac {
        use super::super::mac::*;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn given_a_stored_macos_value_it_decodes_the_token() {
            let token = "perm-am9obg==.é";
            let hex: String = token.bytes().map(|b| format!("{b:02x}")).collect();
            for stored in [
                "go-keyring-base64:cGVybS1hbTlvYmc9PS7DqQ==".to_string(),
                format!("go-keyring-encoded:{hex}"),
                token.to_string(),
            ] {
                assert_eq!(decode(&stored).as_deref(), Ok(token), "{stored}");
            }
        }

        #[test]
        fn given_a_damaged_macos_value_the_error_does_not_show_it() {
            for stored in [
                "go-keyring-base64:s3cret*",
                "go-keyring-encoded:s3cret",
                "go-keyring-encoded:abc",
            ] {
                let e = decode(stored).unwrap_err();
                assert!(!e.contains("s3cret") && !e.contains("abc"), "{e}");
            }
        }

        #[test]
        fn given_a_token_the_command_line_is_the_one_go_keyring_writes() {
            assert_eq!(
                set_line("ytrack:tools.acme.com/youtrack", "token", "perm-x").as_deref(),
                Ok(
                    "add-generic-password -U -s ytrack:tools.acme.com/youtrack -a token -w go-keyring-base64:cGVybS14\n"
                )
            );
            let odd = set_line("ytrack:a'b", "token", "x").unwrap();
            assert!(odd.contains(r#" -s 'ytrack:a'"'"'b' "#), "{odd}");
            assert!(set_line("ytrack:a", "token", &"x".repeat(4000)).is_err());
        }

        /// A stand-in for /usr/bin/security that keeps one entry in a file.
        #[test]
        fn given_the_security_tool_it_stores_finds_and_deletes() {
            let dir = std::env::temp_dir().join(format!("ytrack-security-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let tool = dir.join("security");
            std::fs::write(
                &tool,
                r#"#!/bin/sh
db="$(dirname "$0")/db"
gone() { echo "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain." >&2; exit 44; }
case "$1" in
-i) read -r _ _ _ service _ user _ secret; echo "$service $user $secret" > "$db" ;;
find-generic-password) [ -f "$db" ] || gone; read -r s u secret < "$db"; [ "$s $u" = "$3 $5" ] || gone; echo "$secret" ;;
delete-generic-password) [ -f "$db" ] || gone; rm "$db" ;;
esac
"#,
            )
            .unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            let tool = tool.to_str().unwrap();
            assert_eq!(get(tool, "ytrack:h", "token"), Ok(None));
            assert_eq!(delete(tool, "ytrack:h", "token"), Ok(false));
            assert_eq!(set(tool, "ytrack:h", "token", "perm-é"), Ok(()));
            assert_eq!(get(tool, "ytrack:h", "token"), Ok(Some("perm-é".into())));
            assert_eq!(get(tool, "ytrack:other", "token"), Ok(None));
            assert_eq!(delete(tool, "ytrack:h", "token"), Ok(true));
            assert_eq!(get(tool, "ytrack:h", "token"), Ok(None));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
