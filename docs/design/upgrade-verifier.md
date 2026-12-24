# Upgrade signature verification outside the ytrack binary

Status: superseded by [ytrack in Rust](rust-port.md#signature-verification).
Releases up to 0.10 work as described here. Later ones are written in Rust and
check signatures inside ytrack with `sigstore-verify`, so they carry no helper.
The code below stays only as part of the Go reference the parity tests use
(`cmd/ytrack-verify`, `internal/upgrade/verifier*.go`); `internal/sigverify`
also serves the program `go install` builds. The Makefile targets and the
GoReleaser configuration this note names are gone.

## Problem

`ytrack upgrade` verifies the release's Sigstore bundle with sigstore-go.
Go runs every linked package's `init`, so linking sigstore-go in `ytrack`
made every command pay for it, including `--version` and `--help`.
sigstore-go brings in Rekor's generated client, go-openapi, govalidator,
gRPC, protobuf and go-tuf: 326 of 690 packages and 142 of 286 package
inits. govalidator alone takes about 2 ms of init. Only `upgrade` uses any
of it.

## Decision

Verification runs in a separate executable, `ytrack-verify`
(`cmd/ytrack-verify`). It is the only binary that links sigstore-go,
through `internal/sigverify`, which holds the same `VerifyBundle` code as
before.

Release builds of `ytrack` embed the helper, gzip-compressed, one copy per
platform (`make verifier-blobs`, then `go build -tags verifierblob`). During
an upgrade, `upgrade.Embedded` does the following:

1. It writes the helper into a new private directory next to the installed
   binary (mode 0700, created with `O_EXCL`). An upgrade must be able to
   write there anyway, and the directory can run executables. If that
   fails, it uses the system temp dir.
2. It writes the bundle and the checksums file to a private temp dir and
   runs `ytrack-verify --bundle B --artifact A`.
3. It accepts the signature only if the helper exits 0 **and** prints
   exactly `verified sha256:<digest of the bytes ytrack holds>`. A crash, a
   silent exit 0, or a confirmation for other bytes is a refusal.
4. It removes the helper. Leftovers older than an hour (from a killed run,
   or a helper Windows still had locked) are removed on the next run.

The embedded bytes sit in read-only data, so other commands never read
them and they do not count toward RSS.

### What is unchanged

- The checks are the same: Fulcio chain to the TUF-distributed trusted
  root, Rekor v1/v2 entry or RFC 3161 timestamp, SCT, artifact digest, and
  the tag-only workflow identity.
- The identity is compiled into the helper. The helper has no flag that
  changes it or turns off the SCT check.
- The helper's only extra flag, `--trusted-root FILE`, verifies offline
  against a trusted-root snapshot, for tests. ytrack never passes it. Anyone
  who can choose the helper's arguments is already running code as the user.
- A build without the helper refuses to install anything. There is no
  fallback that skips the signature. `Downloader` with no verifier refuses
  every release.
- The release archive, `checksums.txt`, the bundle, `install.sh`,
  `install.ps1` and the Homebrew cask are unchanged. Installed ≤0.8.0
  binaries extract `ytrack` from the next archive as before, and the binary
  they install already carries its helper.

### Trust in the helper

The helper is part of the `ytrack` binary, whose bytes were covered by the
signed checksums file when they were installed (by `install.sh`, which
checks the SHA-256 and checks the signature when cosign is present, or by a
verified `ytrack upgrade`). The helper therefore needs no check of its own,
and there is no first-install bootstrap problem.

While it runs, the helper sits in the install directory. Anyone who can
write there could replace `ytrack` itself, so this adds no new trust
boundary.

### Source builds (`go install`, plain `go build`)

These builds have no blob, so they cannot verify a release. Instead of
upgrading:

- `ytrack upgrade` prints `go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest`
  (or `@<tag>` with `--version`) and changes nothing.
- The background upgrade does not start.

For these builds the Go module proxy and checksum database vouch for the
source. This is a behavior change: until 0.8.0, a `go install` binary
replaced itself with the release binary.

## Options considered

**(a) Ship `ytrack-verify` in the release archive next to `ytrack`.**
Rejected. It is the same split, but the helper reaches the user through the
installers instead of inside the binary, which causes these problems:

- It changes the archive and installer contract (`.goreleaser.yaml`
  `files`, `install.sh`/`install.ps1` extraction and their tests, the
  Homebrew cask, manual installs).
- Every installed ≤0.8.0 binary extracts only `ytrack`. After its next
  upgrade, the new `ytrack` would have no helper and could not upgrade
  again until the user reinstalls. The background upgrade would fail
  silently on every machine.
- A helper missing or from another version (manual copies, partial
  installs) would be a new way for upgrades to fail.

Its only advantage is a smaller `ytrack` (about 14 MB instead of 21 MB).
Disk size is the cheapest of the three costs.

**(b) Verify Sigstore bundles with the standard library.**
Rejected. Matching sigstore-go means reimplementing all of the following:

- X.509 chain building to Fulcio with Sigstore's certificate extensions
- SCT checks over the reconstructed precertificate TBS (ASN.1 surgery)
- Rekor v1 signed entry timestamps over canonical JSON
- RFC 6962 inclusion proofs and signed-note checkpoints
- Rekor v2 entries
- RFC 3161 timestamp tokens (CMS SignedData, which Go's standard library
  does not parse)
- A TUF client with root rotation, thresholds and expiry

That is thousands of lines of new security-critical code with no upstream
review. It cannot be shown to be "clearly as strong", so it would weaken
the guarantee this change must keep.

**(c) Other ways to avoid the init cost in the same binary.**
None work:

- Go has no lazy package initialization. A linked package always runs its
  `init`.
- `plugin` needs cgo and does not support Windows.
- A `-tags noupgrade` build for package-manager installs would still leave
  the slow binary on `install.sh` and `go install` paths.
- Pruning sigstore-go's tree from the outside is not possible: `verify`
  imports `tlog`, which imports Rekor's generated models.

## Numbers

Method: `REPORT.md`'s `bench.sh` (median of 100 runs, wall time, max RSS
from `/usr/bin/time`), release flags (`-trimpath -s -w`, stamped
Version=0.8.0), linux/amd64, go1.27.4, 14 cores. The machine had a load
average of 12–36, so wall times are ±30%; before and after runs were
interleaved.

| | before (e8f365a) | after |
| --- | --- | --- |
| packages linked (`go list -deps ./cmd/ytrack`) | 690 | 364 |
| package inits (`GODEBUG=inittrace=1`) | 286 | 144 |
| `ytrack --version` wall | 12.9–23.5 ms | 6.5–12.6 ms |
| `ytrack --help` wall | 10.3 ms | 5.7 ms |
| `ytrack issue list` (no host, exit 4) | 10.9 ms | 5.9 ms |
| max RSS (any of the above) | 21.5–22.0 MB | 11.4 MB |
| binary size | 23.9 MB | 21.3 MB (14.1 MB + 7.2 MB gzip helper) |

Upgrade path: the helper runs once per upgrade. Writing and gunzipping it
takes tens of milliseconds, next to seconds of downloads and the TUF
refresh.

## Guards

- `cmd/ytrack/deps_test.go` fails if `cmd/ytrack` links sigstore, TUF,
  go-openapi, govalidator, gRPC or protobuf, with or without the release
  tag, on linux, darwin and windows.
- The release build cannot ship without the helper. `.goreleaser.yaml`'s
  before hooks check that all six blobs exist, and `-tags verifierblob` is
  a compile error without them.
- `internal/sigverify` keeps the signature tests: identity, issuer, tampered
  file, tampered log entry, swapped signature, SCT, untrusted Sigstore, and
  the real v0.2.0 bundle.
- `internal/upgrade/verifier_test.go` runs the real helper on the v0.2.0
  bundle, plus fake helpers that exit 0 silently, confirm the wrong digest,
  or confirm and then fail.
