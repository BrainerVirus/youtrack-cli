# Contributing to ytrack

Thanks for helping. ytrack is a command-line client for JetBrains YouTrack in
the style of `gh` and `glab`, written in Rust.

[AGENTS.md](AGENTS.md) says what lives where, which command runs what, and the
rules a change must keep. It is short and meant for people as much as for
coding agents, so read it first. This page adds how to set up, how a pull
request goes in, and what the maintainer does.

## Set up

You need [rustup](https://rustup.rs) (it fetches the compiler
`rust-toolchain.toml` pins), a C compiler (the crypto library has C code) and
Go (the version in `go.mod`; `GOTOOLCHAIN=auto` fetches the pinned toolchain),
which the tests and the tools need.

```sh
git clone https://github.com/BrainerVirus/youtrack-cli.git
cd youtrack-cli
make build        # bin/ytrack
make build-go     # bin/ytrack-go, the Go reference
```

To build only ytrack, Rust is enough:
`cargo build --release --manifest-path rust/Cargo.toml`, run from the
repository root, where `.cargo/config.toml` is.

Development tools are pinned and need no separate install: rustfmt and clippy
come with the toolchain, golangci-lint, deadcode and govulncheck from
`tools/go.mod` (`go tool -modfile=tools/go.mod <name>`), and the first
`make vulncheck` builds cargo-deny into `bin/tools`.

## Make a change

Branch from `main` and keep the change focused. For anything larger than a
small fix, open an issue first, so the command's shape is agreed before you
write it.

Write tests for the behaviour (Given/When/Then is a good shape). They never
contact a real YouTrack or GitHub: `internal/cmdtest`, `test/parity` and
`test/upgrade` have fake servers.

A new or renamed command or flag also goes in the agent skill
(`skills/ytrack/`) and in the README or `docs/`. Tests fail when one of them
names something that does not exist, but not when something new is missing.

Before you push:

```sh
make fmt          # formats the Rust and the Go code
make lint         # all of CI's lint job, so a local pass is a CI pass
make test
make parity
```

- `make test` takes in the upgrade suite, where real Go and Rust builds upgrade
  to each other from a fake GitHub. `make test-upgrade` runs it alone.
- `make parity` leaves your keyring alone unless you set `PARITY_OS_KEYRING=1`.
- `make lint-workflows` runs zizmor only when it is on your `PATH`; CI always
  does.
- `test/parity/bench.sh` measures speed. A change that makes ytrack slower than
  the Go reference over HTTPS does not ship.
- `make it YTRACK_IT_PROJECT=<short>` tries ytrack on your own YouTrack
  instance. It creates and deletes issues there, so read
  [docs/integration-tests.md](docs/integration-tests.md) first. No pull request
  needs it.

A pull request that touches the crates, the compiler or the release scripts also
builds and runs ytrack on the six release platforms (the `Build` workflow).

## Commits and pull requests

- PRs are squash-merged and the PR title becomes the commit subject, which the
  release notes are grouped from. So the title is a
  [Conventional Commit](https://www.conventionalcommits.org/): `feat`, `fix`,
  `perf`, `docs`, `refactor`, `test`, `build`, `ci` or `chore`, with an optional
  scope (`feat(issue): …`) and `!` for a breaking change.
- Fill in the PR template: what and why, scenarios, verification output,
  breaking notes.
- CI must be green. It runs the tests, the parity tests and the upgrade suite on
  Linux, macOS and Windows, `make vulncheck` when dependencies or Go code change,
  and the workflow lint when `.github/` changes.

## The skill bench

The bench gives small models YouTrack tasks with the agent skill installed and a
fake `ytrack`, and grades what they did. It needs a Claude Code login, spends
subscription usage and never runs in CI. Run it before and after a change to the
skill's text: [bench/README.md](bench/README.md).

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
`make release VERSION=vX.Y.Z`. First, in a PR, rename the `Unreleased` section
of `CHANGELOG.md` to the version: the release of a stable tag without its section
fails. The command runs the tests, tags `main` and pushes the tag. The `Release`
workflow then builds each platform on a machine that can run it, and runs the
result there (`build.yml`), packs the archives (`scripts/release/package.sh`),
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

Dependabot's minor and patch updates merge themselves once CI passes. The ones
that need a person get the `needs-review` label or an issue, and nothing is
released on its own. What runs when, what waits for you and the one-time setup
are in [docs/automation.md](docs/automation.md).

## Reporting bugs and security issues

Use the [issue forms](https://github.com/BrainerVirus/youtrack-cli/issues/new/choose)
and never paste tokens or private instance data. Report security
vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes, never in a
public issue.
