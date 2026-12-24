# AGENTS.md

`ytrack` is an unofficial YouTrack CLI modelled on `gh`. Installed copies upgrade themselves in the
background, so a mistake in a release reaches users without their doing anything.

Three programs live here:
- `rust/` is ytrack, the only one that is released.
- `cmd/ytrack-go`, `cmd/ytrack-verify`, `pkg/` and most of `internal/` are the Go version it replaced. It
  is not released; the parity tests compare ytrack against it.
- `cmd/ytrack`, with `internal/bootstrap` and `internal/sigverify`, is a small Go program for `go install`,
  which replaces itself with the signed release.

Why things are as they are: `docs/design/rust-port.md`. Product decisions: the Decisions section of
`docs/YT_CLI_SPEC.md`.

## Commands
- `make build` → `bin/ytrack`
- `make test`, or one part of it: `cargo test --manifest-path rust/Cargo.toml <name>`, `go test ./pkg/...`
- `make parity ARGS='-run TestParityHelp'`: the same command lines through both builds. Without `ARGS` it
  takes minutes, as `make test-upgrade` does, which `make test` includes; run what covers your change, and
  the whole once at the end
- `make lint` is CI's whole lint job. A lint step added to a workflow alone fails a test
- `make lint-workflows` after a change in `.github/`, `make vulncheck` after one in the dependencies
- `make it` writes to the YouTrack account of whoever runs it: only when they ask for it
- `make spec` after a change to a Go command, flag or help text: `rust/src/spec.rs` is generated from them

## A change to what ytrack does
- It goes into `rust/` and into the Go version, with a parity case, in the same PR. The tests that keep
  the docs and the skill honest read the Go command tree.
- A difference from the Go version that stays is listed under "Known differences" in
  `docs/design/rust-port.md`, because users who upgrade look there.
- A YouTrack request that is new, or reads or writes a new attribute, is added to
  `api/contract/youtrack-contract.json`; a weekly check compares that file with live servers.
- The skill in `skills/ytrack/` teaches agents these commands. Measure a change to its text with the bench
  (`bench/README.md`), since small models depend on it.

## What the code does not tell you
- **Tests can reach real servers.** Names such as `acme.youtrack.cloud` exist. Use loopback, or `.invalid`
  and `.example` names, with a fake HOME and configuration folder: ytrack otherwise finds the login and
  keyring of whoever runs the tests.
- **YouTrack translates its answers.** Names, messages and durations follow the user's language. Decide on
  `name`, `id`, minutes, the HTTP status or the `error` code, and print those; accept a `localizedName`
  only as an alias of what a user typed.
- **People go back to the Go version.** It must still load `hosts.yml`, `credentials.yml`, `state.yml`,
  `skills.yml` and the keyring entries that ytrack writes.
- **Release names are a contract.** Installed copies and install scripts look for `release.yml`'s signing
  identity and the archive names, so renaming one leaves users unable to upgrade.
- **Rust and Go differ on text.** Rust's `to_lowercase` maps `Σ` by its place in the word, and
  `to_uppercase` turns `ß` into `SS`. Use `fold.rs`, and `unicode.rs` for what is a letter or a digit, or
  names that match in Go stop matching.
- **Who may see the token is decided in `http/trust.rs`.** It follows Go's certificate rules, because rustls
  accepts an expired root and refuses valid certificates of company servers. After a change there, run
  `TestParityRandomChains` with `PARITY_CHAINS=5000`: it found what the written cases did not.
- **`.cargo/config.toml` belongs at the root.** Cargo reads it from the working directory, and without it
  each HTTPS command takes 50 ms longer.
- **Three systems.** macOS and Windows do not tell `a.C` from `a.c`, CI's Windows machines have no `make`,
  and code under `cfg(windows)` is compiled only there: read that CI job before you call a change done.

## Contracts
- Data goes to stdout and everything else to stderr, so output can be piped. Ask questions only when stdin
  and stdout are terminals.
- Exit codes, as in `gh`: 0 ok, 1 failure, 2 cancelled, 4 login needed. Return a `Fault` (Go: a `clierr`
  error) rather than exiting, so that `main` prints it.
- A token never appears in arguments, logs, errors or `hosts.yml`.
- `--json` field names are ytrack's own and do not change with YouTrack's API.

## Style
- Tests are named "given X, it Y" and check what a user would notice.
- A new crate needs a licence that `rust/deny.toml` allows and a line in `NOTICE`, as does code adapted
  from gh, glab, gojq or Go, which also keeps a header comment.
- Conventional commits.
