# Contributing to ytrack

Thanks for helping. ytrack is a command-line client for JetBrains YouTrack in
the style of `gh` and `glab`, written in Rust (`rust/`). The Go implementation
it replaced is still here, unreleased, as the reference its parity tests
compare with ([docs/design/rust-port.md](docs/design/rust-port.md)).
[AGENTS.md](AGENTS.md) is the full layout and conventions; this page is the
short version.

## Set up

You need [rustup](https://rustup.rs) (it fetches the compiler
`rust-toolchain.toml` pins), a C compiler (the crypto library has C code) and
Go (the version in `go.mod`; `GOTOOLCHAIN=auto` fetches the pinned toolchain),
which the tests and the tools need. To build only ytrack, Rust is enough:
`cargo build --release --manifest-path rust/Cargo.toml`, run from the
repository root, where `.cargo/config.toml` is.

```sh
git clone https://github.com/BrainerVirus/youtrack-cli.git
cd youtrack-cli
make build        # bin/ytrack
make build-go     # bin/ytrack-go, the Go reference
```

`cmd/ytrack` is not ytrack: it is the small program that finishes
`go install …/cmd/ytrack@latest` by replacing itself with the release.

Development tools are pinned and need no separate install: rustfmt and clippy
come with the toolchain, golangci-lint, deadcode and govulncheck from
`tools/go.mod` (`go tool -modfile=tools/go.mod <name>`), and the first
`make vulncheck` builds cargo-deny into `bin/tools`.

## Make a change

1. Branch from `main`. For anything larger than a small fix, open an issue
   first so the command shape can be agreed before you write it.
2. Keep the change focused, and write tests for the behaviour
   (Given/When/Then is a good shape). Tests never contact a real YouTrack or
   GitHub: use the fake servers in `internal/cmdtest`, `test/parity` and
   `test/upgrade`.

   A change to what ytrack does goes into `rust/` and into the Go reference
   (`pkg/`, `internal/`) in the same PR, with a case in `test/parity`. New
   commands, flags and help texts are written in the reference; `make spec`
   copies them to `rust/src/spec.rs`.
3. A new REST call goes in `api/contract/youtrack-contract.json`; tests
   check every request against it.
4. A new or renamed command or flag is reflected in the agent skill under
   `skills/ytrack/` (a test fails when the skill names something that does not
   exist) and in the README or `docs/`. A change to the skill's text is
   measured with the skill bench before and after
   (`go run ./bench --model claude-haiku-4-5 --repeat 3`, then
   `go run ./bench compare`); see [bench/README.md](bench/README.md).
5. Verify:

   ```sh
   make fmt          # rustfmt, gofumpt + goimports
   make lint         # exactly CI's lint job: rustfmt, clippy, go vet, golangci-lint, go mod tidy, deadcode
   make test         # cargo test and go test -race ./...
   make parity       # the same command lines through ytrack and the Go reference
   make vulncheck    # if you changed dependencies: cargo-deny and govulncheck
   ```

   `make lint` is the only lint definition: CI's lint job runs it and nothing
   else, so a local pass is a CI pass. A new lint step goes in the Makefile,
   never in a workflow alone; a test fails otherwise. `make lint-workflows`
   (actionlint, plus zizmor when it is on your PATH) is the workflow lint
   when you change `.github/`.

   `make test` includes the drift tests: every `ytrack` command and flag
   named in the skill, the README and `docs/` must exist in the reference's
   command tree, which `make parity` compares with ytrack's own. On Linux it
   also includes the upgrade suite (`make test-upgrade` runs it alone), where
   Go and Rust builds upgrade to each other from a fake GitHub.

   `make parity` can take one test: `make parity ARGS='-run TestParityHelp'`.
   It never touches your keyring unless you set `PARITY_OS_KEYRING=1`.
   `test/parity/bench.sh` measures speed; a change that makes ytrack slower
   than the reference over HTTPS does not ship.

   `make it YTRACK_IT_PROJECT=<short>` runs the opt-in suite against your own
   YouTrack instance (add `YTRACK_IT_HOST=<name>.youtrack.cloud` when it is
   not your default host): it creates issues prefixed `ytrack-it` and tags
   named `ytrack-it-<run id>-*`, works on them and deletes them, and refuses
   hosts other than `*.youtrack.cloud` unless you allow one. Read [docs/integration-tests.md](docs/integration-tests.md)
   first. It is never required for a PR.

   A PR that touches the crates, the compiler or the release scripts also
   builds and runs ytrack on the six release platforms (`Build` workflow).

## Commits and pull requests

- [Conventional Commits](https://www.conventionalcommits.org/): `feat`, `fix`,
  `docs`, `refactor`, `test`, `build`, `ci`, `chore`, with an optional scope
  (`feat(issue): …`). Mark a breaking change with `!`.
- PRs are squash-merged and **the PR title becomes the commit subject**, which
  the release notes are grouped from. Keep it a valid conventional commit.
- Fill in the PR template: what and why, scenarios, verification output,
  breaking notes.
- CI must be green: lint, tests and the parity tests on Linux, macOS and
  Windows on every change, plus `make vulncheck` when dependencies or Go code
  change and workflow lint (actionlint, zizmor) when `.github/` changes.

## The skill bench

`go run ./bench --model claude-haiku-4-5 --repeat 3` gives Claude Code
YouTrack tasks in throwaway projects with the skill installed and a fake
`ytrack`, and grades what the model did (pass rate and tokens per case). It
needs a Claude Code login, spends subscription usage and never runs in CI;
`make test` runs only its unit tests. Compare a skill change against a
baseline with `go run ./bench compare <before> <after>`. Details, flags and
cases: [bench/README.md](bench/README.md).

## The REST contract

The REST surface ytrack relies on is listed by hand in
`api/contract/youtrack-contract.json`, derived from JetBrains' public
[YouTrack REST API docs](https://www.jetbrains.com/help/youtrack/devportal/youtrack-rest-api.html).
Tests check every request of the Go reference against it, the parity tests
check that ytrack sends the same ones, and the weekly `openapi-contract`
workflow checks it against the live API descriptions of youtrack.jetbrains.com
and a YouTrack Cloud instance (YouTrack Server has no public instance to
download one from).

- `types` lists the attributes ytrack reads or writes; `writes` lists, by
  entity, the attributes ytrack sets at the top level of a JSON request body.
  A request that writes an attribute missing from `writes` fails the tests,
  and the weekly check fails when the description marks a written attribute
  `readOnly`. An endpoint with `"body": "reference"` adds an existing entity
  to a collection (a tag, a link), so its body writes nothing. A write that
  YouTrack accepts although the description marks it `readOnly` goes in
  `readOnlyWrites` with its evidence.
- `api/contract/openapi-snapshot.json` is a digest of the
  youtrack.jetbrains.com description (its operations and the attributes of
  the contract's entities). The weekly run lists what changed upstream
  against it (new, removed or deprecated) in the run summary without
  failing, and the daily `Upstream` workflow refreshes it in a PR when
  nothing ytrack uses changed, or opens an issue when something did
  ([docs/automation.md](docs/automation.md)). Refresh it by hand with
  `YTRACK_OPENAPI=<openapi.json> YTRACK_OPENAPI_SNAPSHOT_UPDATE=1 go test ./internal/youtrack/contract -run '^TestUpstreamChanges$'`.
- Run the weekly check locally against a downloaded description with
  `YTRACK_OPENAPI=<openapi.json> go test ./internal/youtrack/adapter/ -run OpenAPI`.

## Releases

The maintainer cuts releases from an up-to-date `main` with
`make release VERSION=vX.Y.Z`. It runs the tests, tags `main` and pushes the
tag. The `Release` workflow then builds and runs each platform on a machine of
its own kind (`build.yml`), packs the archives (`scripts/release/package.sh`),
signs the checksums file with cosign keyless (the workflow's GitHub OIDC
identity), and publishes the GitHub release with notes that start with the
version's `CHANGELOG.md` section (`scripts/release/notes.sh`). The names of the
workflow and of the release files are a contract with every installed ytrack.

There is no local dry run. The `Build` workflow builds the same binaries on a
pull request, and a release candidate (`make release VERSION=vX.Y.Z-rc.1`) goes
through the whole release without reaching anyone: the background upgrade
ignores prereleases. Install it with `ytrack upgrade --version vX.Y.Z-rc.1`.

To rerun a release, dispatch the workflow from the tag itself, never from a
branch: `gh workflow run release.yml --ref v0.7.0 -f tag=v0.7.0`. The
signature's identity is the ref the run was dispatched from, and
`ytrack upgrade` and the install scripts accept only `refs/tags/vX.Y.Z[-pre]`;
the workflow refuses a dispatch whose ref is not the tag it releases.

## Dependency automation

Dependabot's minor and patch PRs merge themselves once CI passes; majors, and
what signs releases, checks signatures or carries the requests, wait with the
`needs-review` label. A daily
`Upstream` workflow (`scripts/upstream`) proposes Go patch releases and
additive API snapshot refreshes as PRs that merge the same way, and opens one
issue per thing a human must look at: a new Go minor, a new major of a key
module, a YouTrack release, an API change ytrack uses, a stable Rust or a
cosign release. A red `CI` or `Vulnerabilities` run on `main` opens an issue too.
Nothing releases on its own. What runs when, what needs you, and the one-time
setup (the `AUTOMATION_TOKEN` secret, auto-merge, the `main` ruleset):
[docs/automation.md](docs/automation.md). Preview a run with
`go run ./scripts/upstream check`.

## Reporting bugs and security issues

Use the [issue forms](https://github.com/BrainerVirus/youtrack-cli/issues/new/choose)
and never paste tokens or private instance data. Report security
vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes, never in a
public issue.
