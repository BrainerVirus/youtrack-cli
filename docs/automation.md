# Dependency and upstream automation

ytrack keeps its dependencies current and watches the upstreams it depends
on without a person starting anything. Compatible updates merge themselves
once CI passes; anything incompatible or worth a look opens an issue and is
never merged automatically. Releases stay manual (`make release`). The
decisions come from semver and the tables below, not from a model.

| Piece | When | What it does |
|---|---|---|
| `.github/dependabot.yml` | weekly; security updates when an advisory appears | the crates (`rust/`), Go modules (root and `tools/`) and GitHub Actions: one grouped PR per ecosystem for minor and patch updates, one PR per major and per dependency that is always reviewed (the sigstore crates share one, because they only build together). A release must be 7 days old first; security updates skip that cooldown. |
| `.github/workflows/dependabot-automerge.yml` | a Dependabot PR opens | approves minor and patch PRs and turns on auto-merge (squash); labels the rest `needs-review`, and a major also opens one issue |
| `.github/workflows/upstream.yml` + `scripts/upstream/` | daily 05:37 UTC, or by hand | Go toolchain, next majors of key modules, YouTrack releases, the REST API description, the Rust compiler and cosign: one PR or one issue per signal |
| `.github/workflows/ci-failure-issue.yml` | `CI` or `Vulnerabilities` completes | on `main`, `dependabot/*` and `upstream/*`: a failure opens one issue per workflow and branch, a pass closes it |
| `.github/workflows/openapi-contract.yml` | Mondays 06:17 UTC | checks `api/contract/youtrack-contract.json` against the live descriptions and keeps one `api-drift` issue while it fails |
| `.github/workflows/vulncheck.yml` | Mondays, and on Go or dependency changes | `make vulncheck`: cargo-deny on the crates (advisories, licences, sources, bans) and govulncheck on the Go code; a failure on `main` also opens an issue |

## Decision table

| Source | Patch | Minor | Major |
|---|---|---|---|
| Crates, Go modules, GitHub Actions (Dependabot) | auto-merge | auto-merge | `needs-review` label + issue; a human merges |
| What signs releases, checks signatures or carries the requests: `sigstore/cosign-installer` and the crates `sigstore-*`, `rustls`, `aws-lc-rs`, `ureq` (Dependabot) | `needs-review` | `needs-review` | `needs-review` + issue |
| Go toolchain (`toolchain` line in go.mod) | PR on `upstream/go-toolchain`, auto-merge | issue | issue |
| Key modules' next major (cobra, pflag, go-gh, cli/browser, sigstore-go, golangci-lint) | - | - | issue (a new major is a new module path, which Dependabot never proposes) |
| YouTrack (JetBrains releases API) | - | issue per release line (2026.3, 2026.4, …) | same |
| Rust (`rust-toolchain.toml`), cosign (`release.yml`), both pinned exactly | issue | issue | issue |

The REST API description of youtrack.jetbrains.com is compared with
`api/contract/openapi-snapshot.json` every day:

- **Nothing changed**: nothing happens, and a leftover snapshot PR is closed.
- **Only changes that leave ytrack's contract alone** (new operations or
  attributes, an attribute ytrack never touches removed, a new YouTrack
  version): a PR on `upstream/openapi-snapshot` refreshes the snapshot and
  lists the changes; it merges itself once CI passes.
- **An operation, entity or attribute ytrack uses is removed or deprecated**
  (`youtrack-contract.json` lists what ytrack calls, reads and writes): an
  issue lists those items and the snapshot is left alone. A removed item also
  fails the weekly contract check, whose `api-drift` issue tracks the live
  breakage; a deprecation shows up only here, before it breaks anything.
  Refresh the snapshot by hand once ytrack is fixed (CONTRIBUTING.md, "The
  REST contract").

PR titles are Conventional Commits, because the squash subject is the
release-notes line: `fix(deps): …` for the crates (listed under "Bug fixes"),
`build(deps): …` for the Go modules, `tools/` and the Go toolchain (under
"Other changes"; ytrack itself has none of them), `ci(deps): …` for actions and
`chore(contract): …` for the snapshot (both left out of the notes).

Why the Rust compiler is a person's decision: some stable versions compiled
correct code wrongly until a patch release, and the tests of one build do not
prove the next. `rust-toolchain.toml` names the versions to stay above. A PR
that changes it also builds and runs all six release platforms.

## What needs a human

- `needs-review` Dependabot PRs and their issues: read the notes, then merge
  (squash) or close the PR.
- Review issues (`upstream-review`): a new Go minor or major, a new major of a
  key module, a stable Rust or a cosign release, a YouTrack release, an API
  change ytrack uses. Act, then close the issue; a closed one is never opened
  again for the same item and version.
- A new YouTrack release: dispatch the contract check
  (`gh workflow run openapi-contract.yml`) and run the integration suite
  against an instance on that version (`make it YTRACK_IT_PROJECT=<short>`,
  [integration-tests.md](integration-tests.md)). CI cannot run it: the suite
  needs a live instance and a token, and YouTrack Server has no public one.
- Break issues (`upstream-break`): `CI` or `Vulnerabilities` fails on `main`, or CI
  fails on an automation branch (whose PR then cannot merge). They close
  themselves when the workflow passes there again.
- Releases: `make release VERSION=vX.Y.Z` after the CHANGELOG PR.
  Merged dependency updates are in the next release; nothing releases on its
  own.

## Idempotency

Every run can repeat without duplicating anything. Each issue carries a
hidden marker, `<!-- upstream:kind=review;item=youtrack;version=2026.3 -->`;
the tool lists open and closed issues with the `upstream` label through the
REST API (every page; not the search index, which lags) and matches it.

- Review issues: one per item and version line (the exact version for
  Rust and cosign; the version plus a digest of the affected items for
  an API change). Open or closed, an existing one means "already noticed".
- Break issues: one per workflow and branch. A repeat failure comments once
  per run; a failure after it was closed reopens it.
- PRs: one fixed branch per signal, force-pushed only when its tree changes,
  so a rerun neither restarts CI nor resets auto-merge; the PR is updated,
  never opened twice, and closed once its signal is gone.

## Dry run

Outside CI the tool changes nothing by default:

```sh
go run ./scripts/upstream check --plan /tmp/plan.json   # what it found and decided
go run ./scripts/upstream publish --plan /tmp/plan.json # the issue and PR actions it would take
```

`publish` lists the existing issues with your `gh` login, so it reports which
issues already exist. In Actions, run the Upstream workflow by hand with
`dry_run` checked. A source that cannot be reached is printed and fails the
run after the other signals are published.

## Why `AUTOMATION_TOKEN`

No workflow pushes to `main`: releases are a tag the maintainer pushes, and
the CHANGELOG goes in by PR. So the token is not there to get past the `main`
ruleset (the ruleset lets nobody but repository admins bypass it). It is
needed because GitHub ignores what `GITHUB_TOKEN` does when deciding which
workflows to start:

- a PR opened or pushed with `GITHUB_TOKEN` (the `upstream/*` PRs) gets no CI,
  so the required checks never report and it never merges;
- a merge done with it (auto-merge enabled by the workflow) starts no `CI` on
  `main`, so a broken merge would go unnoticed;
- GitHub refuses to merge a change to `.github/workflows/` (Dependabot's
  actions PRs) with a token that lacks the workflows permission, which
  `GITHUB_TOKEN` cannot have.

`AUTOMATION_TOKEN` is a fine-grained personal access token of a repository
admin for this repository only, with Contents, Pull requests, Issues and
Workflows read and write. It is stored twice: as an Actions secret (Upstream)
and as a Dependabot secret (workflows Dependabot triggers read only those).
Issues and labels use the workflow's own token where it is enough.

## Setup (maintainer, once)

1. Create `AUTOMATION_TOKEN` and store it as an Actions and a Dependabot
   secret.
2. Allow auto-merge (Settings, General, Pull Requests) and turn on
   Dependabot security updates.
3. Add a ruleset on `main`: pull requests required (squash only, no
   approvals needed, since the `upstream/*` PRs are opened with the
   maintainer's token and cannot be self-approved), the `CI` checks `lint`,
   and `test (…)`, `rust (…)`, `upgrade (…)` and both halves of
   `parity (…, …)` for `ubuntu-latest`, `macos-latest` and `windows-latest`
   required (the last three test what ships; without them a crate update could merge on the Go
   tests alone), no force pushes or deletion, and
   Repository admin as the only bypass. Without required checks auto-merge would merge at once instead of
   waiting for CI. The `Workflows` job `lint-workflows` (actionlint and
   zizmor) stays optional: it runs only when `.github/` changes, so requiring
   it would block every other PR. Job names are unique across workflows, so
   each required context names one job.

`CI` skips changes only to `docs/YT_CLI_SPEC.md`, `AGENTS.md`, `LICENSE` or
`NOTICE`, so a PR that touches only those never gets the required checks: an
admin merges it with the bypass. No automation PR touches them.
