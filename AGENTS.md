# AGENTS.md

`ytrack`: unofficial YouTrack CLI in Rust, modelled on `gh`. Releases are built from `rust/`.
The Go implementation it replaced stays as the reference of the parity tests and is not released
(`docs/design/rust-port.md`).
Spec: `docs/YT_CLI_SPEC.md` (its Decisions section wins over the body).

## Commands
- `make build` → `bin/ytrack` (Rust, as a release has it); `make build-go` → `bin/ytrack-go` (the reference)
- `make test`: `go test -race ./...` (on Linux with the upgrade suite, `make test-upgrade`) and `cargo test`
- `make parity`: the same command lines through both builds, which must match (`scripts/parity.sh`,
  also CI's). `make spec` rewrites `rust/src/spec.rs` and the completion data from the Go command tree
- `make lint` is CI's whole lint job and `workit check lint` (`.workit/checks.json`): `go vet`,
  golangci-lint (its gofumpt/goimports too), `go mod tidy -diff` in both modules, deadcode,
  `cargo fmt --check`, clippy with warnings denied. Add a lint step there, never to CI alone
  (`scripts/lintparity_test.go`). `make lint-workflows` (actionlint, zizmor), `make fmt`
- `make vulncheck`: govulncheck, and cargo-deny on the crates (`rust/deny.toml`)
- Tools come from `tools/go.mod`, `rust-toolchain.toml` and the Makefile's pins, not PATH.

## Layout: ytrack (`rust/src`)
- `main.rs` dispatch and exit codes; `spec.rs` the command tree with its help, generated, never edited;
  `flags.rs` parsing and suggestions; `fault.rs` errors and their exit codes
- One module per command group: `api`, `auth`, `issue/{read,write}`, `work_item`, `fields`
  (`project fields`), `lookup` (tags, saved searches), `skill`, `completion`, `doctor`, `feedback`, `upgrade`
- `http.rs` every YouTrack request: token, retries, redirects, proxies, TLS, paging, redacted debug log
- `fields/{resolve,encode}.rs` the only place that decides which custom field value is written
- `config.rs` YAML files, host and token choice; `keyring.rs`; `prompt.rs`; `editor.rs`
- `output.rs` JSON, tables, color; `jq/` a port of gojq; `template.rs` a port of Go templates
- `upgrade/` releases, signature check (`verifier.rs`, sigstore-verify), background upgrade, `state.yml`
- `.cargo/config.toml` build settings that HTTPS speed and Windows need; it must stay at the root

## Layout: Go
- `cmd/ytrack` + `internal/bootstrap`: the small program `go install` builds; its first run replaces it
  with the signed release of its version. `internal/sigverify` is its signature check
- `cmd/ytrack-go`, `pkg/`, `internal/`: the reference. `pkg/cmd/<group>/<verb>` one package per
  command, `internal/youtrack/adapter` typed API calls. `cmd/ytrack-verify` is part of it
- `test/parity` compares both builds; `test/upgrade` upgrades Go and Rust builds to each other;
  `test/integration` runs `bin/ytrack` on a real instance (opt-in)
- `internal/cmdtest` in-process command runner + fake YouTrack server for tests
- `api/contract/youtrack-contract.json` hand-written list of the endpoints, query params,
  `fields=` attributes read and body attributes written (`writes`; `readOnlyWrites` lists the
  accepted writes the spec marks readOnly) ytrack uses; `adapter/contract_test.go` checks the
  reference's requests against it, and the parity tests hold ytrack to the same requests. The weekly
  `openapi-contract` workflow checks it against each listed live `/api/openapi.json` (never
  committed; a readOnly write fails) and summarizes upstream changes against
  `api/contract/openapi-snapshot.json`. Update it when ytrack requests something new
  (CONTRIBUTING.md, "The REST contract").
- `scripts/upstream` the daily upstream check, CI-failure issues and Dependabot auto-merge
  (`.github/workflows/{upstream,ci-failure-issue,dependabot-automerge}.yml`; docs/automation.md)
- `.github/workflows/build.yml` builds and runs the six release platforms; `release.yml` packs, signs
  and publishes them with `scripts/release`. Never rename `release.yml` or a release file: every
  installed ytrack expects those names

## Conventions
- A change to what ytrack does goes into `rust/` and into the reference in the same PR, with a parity
  case; the drift tests of the docs and the skill read the reference's command tree.
- Data to stdout, everything else to stderr; never prompt unless stdin and stderr are terminals.
- Exit codes (contract, follow gh): 0 ok, 1 failure incl. usage, 2 cancelled,
  4 auth required. Return a `Fault` (Go: a `clierr` error); do not exit inside a command.
- Tokens never in argv, logs, hosts.yml or errors. Tests assert this.
- `--json` field names are domain names, listed per command.
- `hosts.yml`, `state.yml`, the keyring entries and the skill registry must load in the last Go
  release too: people can go back to it.
- Tests: BDD names ("given X, it Y"); assert behavior, not implementation; never the user's own
  keyring or configuration. Go: IO, config, HTTP and prompts come from the Factory.
- A new crate needs a reason, a licence `rust/deny.toml` allows and a line in NOTICE.
- Code adapted from gh, glab, gojq or Go keeps a header comment and a NOTICE entry.
- Conventional commits.
