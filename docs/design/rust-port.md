# ytrack in Rust, and how Go installs move to it

Status: implemented; the first release after 0.10 is built from `rust/`. The Go implementation stays in
the repository as `cmd/ytrack-go`, unreleased, for the parity tests.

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
Prereleases are never installed that way. A stable release is, 24 hours after it is published, which is the
time to take it back: `gh release edit vX.Y.Z --prerelease` and `gh release edit <the one before> --latest`.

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

- RSA keys under 2048 bits are refused.
- Certificate policies are not followed: a chain is refused when a certificate below the trusted one
  requires a policy (`requireExplicitPolicy`) or maps one to or from any policy.
- A chain of more than six intermediate certificates, a CA with a P-224 key and a certificate with an empty
  list of purposes are refused.
- Version 2 certificates are refused, and so are those with dates in a form that RFC 5280 does not allow, or
  with quoted e-mail addresses under name constraints.
- A certificate for a name that ends in a dot does not match that name.
- Some errors have other words: Go adds `(possibly because of ...)` to an unknown authority, and
  names the legacy Common Name when a certificate has no other name.

HTTP, from ureq:

- Requests use HTTP/1.1; Go negotiates HTTP/2 over TLS. `api --include` and `--debug` show it.
- A response with more than 128 headers, a folded header or a blank before a header's colon is an
  error. A header value that is not UTF-8 is shown with U+FFFD.
- A token that is not ASCII and an `HTTP/2.0` status line are errors. A response cut inside a header line is
  asked for again.
- Errors about a response that breaks the protocol, and about JSON of another shape than expected,
  have other words; Go's name its own types. A failed DNS lookup does not name the DNS server.

`--jq` and `--template`:

- Trigonometric, hyperbolic, exponential, gamma, error and Bessel functions may differ in the last
  digits.
- Recursion that is not in last place fails past some 200,000 levels, where gojq goes on. Values nested
  hundreds of thousands of levels deep can end the process when they are compared.
- A `label` with the name of one inside it can be left with `break`, which gojq refuses.
- `strftime` and `strflocaltime` refuse a time billions of years away, which gojq
  formats.
- Templates have no complex numbers, and a string escape such as `"\xff"` that is not UTF-8 gives
  U+FFFD.

Upgrades:

- `ytrack upgrade --version` refuses a signature, or an answer from GitHub, for another release than the
  one named. Go accepts any release this project signed.
- A background upgrade that is cancelled is not recorded as failed, so it is tried again without the
  wait that follows a failure.

Signals:

- The first Ctrl-C or SIGTERM at a question, or while reading standard input, ends the command with
  `cancelled` and exit code 2. Go goes on waiting for the input, and only a second one ends it.

Text and files:

- An attachment whose file name is not UTF-8 is uploaded with U+FFFD in its name; Go sends the bytes
  as they are. Messages show U+FFFD where Go leaves the byte out.
- `--dir` refuses a folder whose name is not UTF-8, and two such files that read the same cannot be attached
  at once. Go takes both.
- `hosts.yml`, `config.yml` and `credentials.yml` files that are damaged or use rare YAML can be refused
  where Go reads them. The error names the file and changes nothing.
- Columns can be padded a space or two differently after some scripts, such as Devanagari, and after
  line separators inside a name.
- An empty value for a flag that takes none, such as `-h=`, has another error text.
- An empty name or ID in YouTrack's own data, which it does not allow, is not treated the same.

## Speed

HTTPS decides whether the port is worth it: every real instance uses it. Built with defaults, the
Rust `issue list` took 63 ms over HTTPS against Go's 34 ms, because aws-lc (rustls's crypto library)
seeds its random generator from CPU timing jitter once per process. `.cargo/config.toml` turns that
off, which leaves the system's generator, as in Go: 10 ms against Go's 39 ms in the same run. The file
sits at the repository root because Cargo looks for it from the working directory, not from
`rust/Cargo.toml`. rustls's other library, ring, is as fast and 2 MB smaller, but rustls has
deprecated it for lack of post-quantum key exchange.

The build is optimized for size (`opt-level = "s"`). Measured on 2026-12-24 with every command in
place, that made the Linux binary 7.5 MB instead of 11.1 MB (Go: 20.8 MB), with `issue list` as fast
within the noise and `--jq` over 20,000 issues up to 8% slower. `"z"` saved 0.4 MB more and made that
`--jq` 25% slower.

The static Linux build keeps musl's allocator. mimalloc made `issue list` over HTTPS 9.2 ms instead of
11.8 ms (Go: 22.6 ms) and heavy `--jq` twice as fast, but doubled the memory of an ordinary command
(13.7 MB instead of 6.6 MB; Go: 19.2 MB), added 0.6 ms to every start, and is more C code to trust.

`test/parity/bench.sh` measures HTTP and HTTPS. A change that makes an HTTPS case slower than Go does
not ship.

## Other ways ytrack is installed

- **Homebrew:** there is no tap yet, so the documentation no longer offers it. ytrack still recognizes
  a copy that a package manager installed and leaves it alone.
- **`go install`:** those builds carry no verifier, so `ytrack upgrade` prints
  `go install …/cmd/ytrack@latest`, and installed copies cannot be changed. So `cmd/ytrack` is now a
  small Go program (`internal/bootstrap`) that finishes the move by itself: on its first run it
  downloads the release of its own version, checks the signature for that exact tag with sigstore-go,
  the SHA-256 and the new binary's `ytrack version`, replaces itself, and runs the command it was
  given. The user runs the one command they always ran, and the Rust build upgrades itself from then
  on. The program prints one line on stderr, because a download should not be silent; stdout and the
  exit code are the command's own.

  Tried on 2026-12-24 with `go install …@latest` from a local module proxy and the real v0.10.1
  release: the first run took 7 s, and later runs are the plain binary. Offline or in a read-only
  folder it fails, changes nothing and tries again on the next run. It also says so when the tag
  exists but its release files do not yet, and when the system has no release build (FreeBSD,
  32-bit). On Windows it moves the running file aside.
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
- **Upgrade suite:** a build of the Go 0.10.1 code upgrades to a Rust release served by a fake
  GitHub and back again, and both builds make the same requests, files and messages on the way.
- `make parity` and `make test-upgrade` run them, and so does CI, on Linux, macOS and Windows.
- The Go code stays while the parity suite needs it. A change of behavior goes into both.

## How it is built and released

- `rust-toolchain.toml` pins the compiler for everyone; `scripts/upstream` opens an issue for a new one.
- `.github/workflows/build.yml` builds each of the six platforms on a machine that can run it, and runs
  the result there. `release.yml` calls it for a tag, packs the archives with `scripts/release`, signs
  the checksums with cosign and publishes. The job that signs compiles nothing. This replaced
  GoReleaser, which builds on one machine and could not run what it built.
- `make vulncheck` checks the crates' advisories, licences and sources (`rust/deny.toml`).
