# ytrack in Rust, and how Go installs move to it

Status: in progress on `feature/rust-port`.

## Goal

Replace the Go implementation with a Rust one that has the same commands, flags, output, exit codes,
files and requests, and that starts faster, uses less memory and is smaller. Someone running a Go
ytrack gets the Rust one through `ytrack upgrade`, or through the background upgrade, and notices
nothing else.

## What a Go ytrack expects of a release

Installed versions cannot be changed, so a Rust release must satisfy the code they already run
(`internal/upgrade`, `internal/update` at v0.10.1):

| The installed Go ytrack | So a Rust release |
| --- | --- |
| Downloads `ytrack_<version>_<os>_<arch>.tar.gz` (`.zip` on Windows), with Go's names for the six platforms (`linux`, `darwin`, `windows`; `amd64`, `arm64`) | keeps those names, not Rust target triples |
| Extracts the first regular file called `ytrack` (`ytrack.exe`) from it | keeps that name in the archive |
| Reads the SHA-256 from `ytrack_<version>_checksums.txt` | writes the same file |
| Requires `…_checksums.txt.sigstore.json`, signed by `.github/workflows/release.yml` at a `refs/tags/vX.Y.Z` tag of this repository | is still built and signed by a workflow with that exact path |
| Runs the new binary's `ytrack version`, which must exit 0 and contain the version | prints the plain version. A suffix such as `-rust` would also stop the release check, which only accepts `X.Y.Z` and prereleases |
| Runs the new binary's `ytrack skill sync` | has that command from its first release |
| Runs the binary on whatever Linux it is on, because the Go build is static | links statically (musl). A glibc build would fail the check above on Alpine and on older distributions, and leave those installs stuck |

The background upgrade installs a release 24 hours after it is published, without asking. The first
Rust release therefore reaches every install with `auto_upgrade` on within about two days.
Prereleases are never installed that way, so the port ships as `vX.Y.0-rc.N` first and is tried with
`ytrack upgrade --version`.

Going back must work too: `ytrack upgrade --version v0.10.1` from the Rust build installs the last Go
release, by the same checks.

## What the Rust build must read and write unchanged

- **`hosts.yml`, `config.yml`, `credentials.yml`**, the project cache and `state.yml`, including the
  release cache, the failure backoff and the pending notices. Both versions may run on one machine
  during the change, so what Rust writes must also load in Go.
- **The keyring entries** written by go-keyring, whose layout differs per platform:
  - Linux: Secret Service items with the attributes `service` and `username`, in the login collection.
  - macOS: written through `/usr/bin/security`, with the secret stored as
    `go-keyring-base64:<base64>` (older entries: `go-keyring-encoded:<hex>`). Reading it without
    decoding would send a wrong token. Using the same tool also keeps the access prompt away: the
    keychain grants access to `security`, not to ytrack.
  - Windows: a generic credential named `<service>:<username>`, usually UTF-8, sometimes UTF-16.
- **The skill registry** and the installed skill copies.
- **Installed shell completions.** The scripts call `ytrack __complete` and parse cobra's answer, and
  an upgrade does not rewrite them. Rust implements `__complete` and `__completeNoDesc`.

## Behavior that a direct port would lose

- **Self-signed servers.** Go accepts a trusted certificate that is both a CA and the server's own;
  rustls refuses it (`CaUsedAsEndEntity`). Self-hosted YouTrack servers often have one. The Rust
  build accepts it only when that exact certificate, or the CA that signed it directly, is in the
  system's trust store, and its name, dates and purpose are valid.
- **`--jq` and `--template`** follow gojq and Go templates, and need tests of their own.
- **Proxy variables**, IPv6, the retry rules and the redirect rules (never send the token outside the
  service URL).

## Known differences

Where the Rust build does not do what the Go build did. Each one is a recorded ruling.

Stricter on purpose:

- **Redirects.** One whose path keeps a dot segment, such as `%2e%2e`, `..%2f` or `..;`, is refused
  when the service URL has a path, because the server could resolve it to a place outside. `api`
  refuses such a path too. Go sends the token to both. A redirect to a URL with a user name is also
  refused.
- **Proxies.** A value of `HTTP_PROXY` or `HTTPS_PROXY` that cannot be read is an error, which does
  not show the value. Go ignores it and connects directly.

TLS, from rustls and its checks:

- RSA keys under 2048 bits and certificates with a critical policy constraint
  (`requireExplicitPolicy`) are refused.
- A server certificate that is a CA itself needs its issuer in the trust store: intermediate
  certificates that the server sends are not followed, and an issuer with name constraints is refused.
- A wildcard directly below the top level, such as `*.localhost`, matches nothing.
- Some errors have other words: Go adds `(possibly because of ...)` to an unknown authority, and
  names the legacy Common Name when a certificate has no other name.

HTTP, from ureq:

- Requests use HTTP/1.1; Go negotiates HTTP/2 over TLS. `api --include` and `--debug` show it.
- A response with more than 128 headers, a folded header or a blank before a header's colon is an
  error. A header value that is not UTF-8 is shown with U+FFFD.
- Errors about a response that breaks the protocol, and about JSON of another shape than expected,
  have other words; Go's name its own types. A failed DNS lookup does not name the DNS server.

`--jq` and `--template`:

- Trigonometric, hyperbolic, exponential, gamma, error and Bessel functions may differ in the last
  digits.
- Recursion that is not in last place fails past some 50,000 levels, where gojq goes on. Values nested
  hundreds of thousands of levels deep can end the process when they are compared.
- Regular expressions know the usual Unicode classes and scripts, not all of them.
- Templates have no complex numbers, and a string escape such as `"\xff"` that is not UTF-8 gives
  U+FFFD.

## Speed

HTTPS decides whether the port is worth it: every real instance uses it. Built with defaults, the
Rust `issue list` took 63 ms over HTTPS against Go's 34 ms, because aws-lc (rustls's crypto library)
seeds its random generator from CPU timing jitter once per process. `.cargo/config.toml` turns that
off, which leaves the system's generator, as in Go: 10 ms against Go's 39 ms in the same run. The file
sits at the repository root because Cargo looks for it from the working directory, not from
`rust/Cargo.toml`. rustls's other library, ring, is as fast and 2 MB smaller, but rustls has
deprecated it for lack of post-quantum key exchange.

`test/parity/bench.sh` measures HTTP and HTTPS. A change that makes an HTTPS case slower than Go does
not ship.

## Other ways ytrack is installed

- **Homebrew:** the cask downloads the same archives. Nothing changes.
- **`go install`:** those builds carry no verifier, so `ytrack upgrade` prints
  `go install …/cmd/ytrack@latest`, and installed copies cannot be changed. Once the Go code is gone,
  `cmd/ytrack` becomes a small Go program that finishes the move by itself: on its first run it
  downloads the release of its own version, checks the signature for that exact tag with sigstore-go,
  the SHA-256 and the new binary's `ytrack version`, replaces itself, and runs the command it was
  given. The user runs the one command they always ran, and the Rust build upgrades itself from then
  on. The program prints one line on stderr, because a download should not be silent; stdout and the
  exit code are the command's own.

  Tried on 2026-12-24 with `go install …@latest` from a local module proxy and the real v0.10.1
  release: the first run took 7 s, and later runs are the plain binary. Offline or in a read-only
  folder it fails, changes nothing and tries again on the next run. Still to handle:
  - The tag exists some minutes before its release files do: say so and ask to retry.
  - Systems without a release build (FreeBSD, 32-bit): say how to build from source.
  - Windows, where the running file has to be moved aside.
- **`install.sh`, `install.ps1`:** same names, so nothing changes.

## Signature verification

`sigstore-verify` 0.18, from the Sigstore project, checks releases inside ytrack. It replaces the
embedded Go helper of [upgrade-verifier.md](upgrade-verifier.md). (Another crate, `sigstore`, calls
itself experimental and is not used.)

Measured against v0.10.1 and altered copies of it, next to the Go verifier:

| | Go helper | `sigstore-verify` |
| --- | --- | --- |
| Adds to ytrack | 7.1 MB | 1.8 MB, key refresh included |
| The real release | accepts | accepts |
| Altered checksums, signature, certificate, digest, log entry; no log entry, log proof or timestamp; empty or invalid bundle; another project's signature | refuses all | refuses all |
| This project's signature for another tag | **accepts** (its identity is a pattern) | refuses (it requires the exact tag) |

The crate is a year old and no audit of it was found. What limits the risk: these cases stay in the
test suite, the version is pinned exactly, and the archive's SHA-256 and the `ytrack version` run are
checked as before. Sigstore's current keys come through its TUF repository over ytrack's own HTTP
client, so no async runtime or second HTTP library is linked. That starts from
`rust/assets/sigstore-tuf-root.json`, the root the crate ships.

## How it is checked

- **Parity suite:** every case runs both binaries against their own fake YouTrack and compares
  stdout, stderr, the exit code, the requests sent and the files written.
- **Upgrade suite:** the real v0.10.1 binary upgrades to a Rust release served by a local mirror, on
  each platform; then `auth status` still finds the login, completions still answer, and the way back
  to v0.10.1 works.
- The Go code is removed only when both suites pass.
