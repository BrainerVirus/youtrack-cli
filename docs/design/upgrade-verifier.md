# The signature helper of the Go version

ytrack up to 0.10, and the Go reference in this repository, check a release's
signature in a separate program, `ytrack-verify`. The Rust ytrack does not: it
checks signatures itself ([rust-port.md](rust-port.md#signature-verification)).
This page is for whoever works on the Go code that is left, or wonders how an
installed 0.10 decides that a release may replace it.

## Why a separate program

Go runs the `init` of every package a program links. sigstore-go brings in more
than 300 packages, and linking it made every command pay for them, `--version`
included: about twice the start time and twice the memory. Only `upgrade` uses
it. Go cannot load a package later, so the check moved to a program of its own.

Release builds carried the helper inside the `ytrack` binary, compressed, and
not next to it in the archive. An installed ytrack takes only the file called
`ytrack` out of an archive, so a helper that shipped beside it would have been
missing after the next upgrade, and no later upgrade would have worked.

## What must hold

- `cmd/ytrack-go` never links `internal/sigverify` or sigstore-go;
  `cmd/ytrack-go/deps_test.go` fails if it does. `cmd/ytrack-verify` and
  `cmd/ytrack`, the program for `go install`, do link them.
- ytrack accepts a signature only when the helper exits 0 and prints
  `verified sha256:<digest>` for the bytes ytrack holds. A crash, a silent exit 0
  or a confirmation of other bytes is a refusal.
- The workflow identity a signature must have is compiled into the helper, and no
  flag changes it. It is a pattern that takes any release tag of this repository;
  the Rust build requires the exact tag.
- A Go build without the helper refuses to install a release. `make build-go` and
  a plain `go build` make such builds. The tests that need a complete one build
  the helper themselves, with `-tags verifierblob`.
- During an upgrade the helper is written to a private folder next to the
  installed binary, or in the system's temporary folder if that fails, and
  removed afterwards. Whoever can write next to the binary could replace ytrack
  itself, so this trusts nobody new.
