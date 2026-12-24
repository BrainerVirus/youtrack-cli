use std::time::Duration;

use super::super::{tls_message, tls_provider};
use super::*;

fn trusting(one: &CertificateDer<'static>, distrusted: &'static [&'static str]) -> Trust {
    Trust {
        store: Store {
            file: vec![one.clone()],
            dirs: vec![],
        },
        provider: tls_provider(),
        distrusted,
    }
}

#[test]
fn given_only_one_ssl_variable_the_system_keeps_the_other_place() {
    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMA==\n-----END CERTIFICATE-----\n";
    let root = std::env::temp_dir().join(format!("ytrack-roots-{}", std::process::id()));
    let (own, system) = (root.join("own"), root.join("system"));
    for (dir, text) in [(&own, "MQ=="), (&system, "MA==")] {
        std::fs::create_dir_all(dir.join("d")).expect("a folder");
        for name in ["f.pem", "d/x.pem"] {
            let text = PEM.replace("MA==", text);
            std::fs::write(dir.join(name), text).expect("a file");
        }
    }
    let at = |dir: &std::path::Path, name: &str| dir.join(name).display().to_string();
    let (file, dir) = (at(&system, "f.pem"), at(&system, "d"));
    let read = |own_file: &str, own_dir: &str| -> Vec<u8> {
        let store = Store::at(own_file, own_dir, &["/nowhere", &file], &[&dir]);
        store
            .file
            .iter()
            .chain(&store.in_dirs())
            .map(|c| c[0])
            .collect()
    };
    assert_eq!(read("", ""), b"00");
    assert_eq!(read(&at(&own, "f.pem"), ""), b"10");
    assert_eq!(read("", &at(&own, "d")), b"01");
    assert_eq!(read(&at(&own, "f.pem"), &at(&own, "d")), b"11");
    std::fs::remove_dir_all(root).expect("removed");
}

/// Certificates valid from 2020 to 2100, all with the first one's key as signer: the CA "root",
/// a CA of another name, a "root" that is not a CA, and the server h.example, a CA too.
const CERTIFICATES: &str = "\
-----BEGIN CERTIFICATE-----
MIIBUDCB96ADAgECAgEBMAoGCCqGSM49BAMCMA8xDTALBgNVBAMTBHJvb3QwIBcN
MjAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMA8xDTALBgNVBAMTBHJvb3Qw
WTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASn0CTqFY7wDvPzTMhAyCVwTZSS+w8t
E7UHY8zQnohhYZgqGEKfmTxUvQOqQEBJ76TV6wwbPiMnxkmJKGtM+8aZo0IwQDAO
BgNVHQ8BAf8EBAMCAgQwDwYDVR0TAQH/BAUwAwEB/zAdBgNVHQ4EFgQUAIUdUgJI
XiascPhmtv+rfHba2TYwCgYIKoZIzj0EAwIDSAAwRQIhAJ79M3tmHPeAp8ORlEAH
AwrjYevKkC94C5JeXJSS5eKNAiBOWOpTOfkErBAFWXAf3ByY200MEjA4+6KwZrJo
JvXv/w==
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBUDCB+KADAgECAgECMAoGCCqGSM49BAMCMA8xDTALBgNVBAMTBHJvb3QwIBcN
MjAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMBAxDjAMBgNVBAMTBW90aGVy
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEp9Ak6hWO8A7z80zIQMglcE2UkvsP
LRO1B2PM0J6IYWGYKhhCn5k8VL0DqkBASe+k1esMGz4jJ8ZJiShrTPvGmaNCMEAw
DgYDVR0PAQH/BAQDAgIEMA8GA1UdEwEB/wQFMAMBAf8wHQYDVR0OBBYEFACFHVIC
SF4mrHD4Zrb/q3x22tk2MAoGCCqGSM49BAMCA0cAMEQCIEhfoQqqtkJIp+o9o2bK
KJ+OgATy6UA5mE/EMDqeQw9mAiAOMV9Ak6r/YoMI0M3mOGwq00NSvAJTWUmxqras
0c6voA==
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBLjCB1aADAgECAgEDMAoGCCqGSM49BAMCMA8xDTALBgNVBAMTBHJvb3QwIBcN
MjAwMTAxMDAwMDAwWhgPMjEwMDAxMDEwMDAwMDBaMA8xDTALBgNVBAMTBHJvb3Qw
WTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASn0CTqFY7wDvPzTMhAyCVwTZSS+w8t
E7UHY8zQnohhYZgqGEKfmTxUvQOqQEBJ76TV6wwbPiMnxkmJKGtM+8aZoyAwHjAO
BgNVHQ8BAf8EBAMCAgQwDAYDVR0TAQH/BAIwADAKBggqhkjOPQQDAgNIADBFAiBT
oW3AoZX/Za1Ug9qXIbRm1mGfSBV9RRxhtBphPB3UjgIhAPc76pJkmI+nDgR2RyDi
htYY/RqjULBiWwgmIggnkrY7
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBaTCCAQ+gAwIBAgIBBDAKBggqhkjOPQQDAjAPMQ0wCwYDVQQDEwRyb290MCAX
DTIwMDEwMTAwMDAwMFoYDzIxMDAwMTAxMDAwMDAwWjARMQ8wDQYDVQQDEwZzZXJ2
ZXIwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAARjlEwudtUoHurVwV1iHn7IjTas
R9OykEXPFaVvmDoA3nZY6ONunRANm9g1I1l+nm0fEdkBpR0t+CK5FpGPFwQio1gw
VjAOBgNVHQ8BAf8EBAMCAgQwDwYDVR0TAQH/BAUwAwEB/zAdBgNVHQ4EFgQULg5B
hzWWDHzHwn1Km/eeWhx6xDEwFAYDVR0RBA0wC4IJaC5leGFtcGxlMAoGCCqGSM49
BAMCA0gAMEUCIQCKYNf/MgQVByebjLG1btc19xvbBjyU4vN5vNJU2r0K5QIgSPNn
Fn31bf+BH8aOPbvSLBZtQ291eWgPadw4fMs0t2Q=
-----END CERTIFICATE-----
";

#[test]
fn given_a_ca_as_server_certificate_it_checks_dates_name_and_issuer() {
    let all: Vec<CertificateDer> = CertificateDer::pem_slice_iter(CERTIFICATES.as_bytes())
        .map(|c| c.expect("a certificate"))
        .collect();
    let [root, other, not_a_ca, server] = &all[..] else {
        panic!("four certificates");
    };
    let check = |trusted: &CertificateDer<'static>, name: &str, year: u64| {
        let verifier = trusting(trusted, DISTRUSTED);
        let now = Duration::from_secs((year - 1970) * 31_556_952 + 86_400);
        let now = UnixTime::since_unix_epoch(now);
        let name = ServerName::try_from(name).expect("a name");
        let done = verifier.verify_server_cert(server, &[], &name, &[], now);
        done.map(|_| ()).map_err(|e| tls_message(&e))
    };
    for trusted in [root, server] {
        assert_eq!(check(trusted, "h.example", 2026), Ok(()));
        let why = |name: &str, year: u64| check(trusted, name, year).expect_err("refused");
        assert!(why("h.example", 2019).contains("is before 2020-01-01T00:00:00Z"));
        assert!(why("h.example", 2101).contains("is after 2100-01-01T00:00:00Z"));
        assert!(why("g.example", 2026).ends_with("not g.example"));
    }
    for trusted in [other, not_a_ca] {
        let why = check(trusted, "h.example", 2026).expect_err("refused");
        assert!(why.ends_with("signed by unknown authority"), "{why}");
    }
}

#[test]
fn given_a_key_that_go_distrusts_it_refuses_its_certificates() {
    // The SHA-256 of the key of the CA "root", which signed the server's certificate.
    const KEY: &[&str] = &["0dbaaba2dc5c69ea5ae55dd5edbbf2117bc572eb314eb6bed0d3cd8c42051ca0"];
    let all = certificates(CERTIFICATES.as_bytes());
    let name = ServerName::try_from("h.example").expect("a name");
    let now = UnixTime::since_unix_epoch(Duration::from_secs(1_800_000_000));
    let check = |distrusted| {
        let trust = trusting(&all[0], distrusted);
        trust.verify_server_cert(&all[3], &[], &name, &[], now)
    };
    assert!(check(DISTRUSTED).is_ok());
    assert!(check(KEY).is_err());
}

#[test]
fn given_the_certificates_of_this_system_it_reads_them_all() {
    let store = Store::at("", "", &["/etc/ssl/certs/ca-certificates.crt"], &[]);
    let unread = |c: &&CertificateDer| Certificate::read(c).is_none_or(|c| c.unhandled);
    assert_eq!(store.file.iter().filter(unread).count(), 0);
}
