# AGENTS.md

`ytrack`: unofficial YouTrack CLI in Go + Cobra, modelled on `gh`.
Spec: `docs/YT_CLI_SPEC.md` (its Decisions section wins over the body).

## Commands
- `make build` → `bin/ytrack` (embeds the upgrade verifier, `-tags verifierblob`); `make test` (`go test -race ./...`)
- `make lint` is CI's whole lint job and `workit check lint` (`.workit/checks.json`): `go vet`,
  golangci-lint (its gofumpt/goimports too), `go mod tidy -diff` in both modules, deadcode.
  Add a lint step there, never to CI alone (`scripts/lintparity_test.go`). `make lint-workflows`
  (actionlint, zizmor), `make vulncheck`, `make fmt`. Tools come from `tools/go.mod`, not PATH.

## Layout
- `cmd/ytrack` entry point; `pkg/cmd/<group>/<verb>` one package per command
- `cmd/ytrack-verify` + `internal/sigverify`: the only code that links sigstore-go; release
  builds embed the helper and `internal/upgrade` runs it to verify an upgrade. Never import
  sigverify or sigstore-go from ytrack (`cmd/ytrack/deps_test.go`; docs/design/upgrade-verifier.md).
- `pkg/cmd/root` command tree and `Execute` (error printing, exit codes)
- `pkg/cmdutil` Factory (DI), arg validators, `--json/--jq/--template` flags
- `internal/youtrack/transport` HTTP, auth header, redacted debug log, `APIError`
- `internal/youtrack/adapter` typed API calls; commands never parse raw wire JSON
- `internal/youtrack/adapter/customfields` the only decoder and encoder of custom field `$type`s
  (writes go through the REST API, except period fields, which use a YouTrack command)
- `internal/youtrack/transport/paginate.go` (`Paginate`) the shared `$skip/$top` pager
- `api/contract/youtrack-contract.json` hand-written list of the endpoints, query params,
  `fields=` attributes read and body attributes written (`writes`; `readOnlyWrites` lists the
  accepted writes the spec marks readOnly) ytrack uses; `adapter/contract_test.go` checks requests
  against it, and the weekly `openapi-contract` workflow checks it against each listed live
  `/api/openapi.json` (never committed; a readOnly write fails) and summarizes upstream changes
  against `api/contract/openapi-snapshot.json`. Update it when the adapter requests something new
  (CONTRIBUTING.md, "The REST contract").
- `scripts/upstream` the daily upstream check, CI-failure issues and Dependabot auto-merge
  (`.github/workflows/{upstream,ci-failure-issue,dependabot-automerge}.yml`; docs/automation.md)
- `internal/{config,hosts,auth}` YAML config, URL normalization, keyring store
- `internal/worktime` work item durations and dates (mirrors workit's parser and work date)
- `internal/{iostreams,output,prompter,browser,editor,clierr,build}`
- `internal/cmdtest` in-process command runner + fake YouTrack server for tests

## Conventions
- Get IO, config, HTTP, browser and prompts from the Factory; no globals.
- Data to stdout, everything else to stderr; never prompt unless `CanPrompt()`.
- Exit codes (contract, follow gh): 0 ok, 1 failure incl. usage, 2 cancelled,
  4 auth required. Return `clierr` errors; do not call `os.Exit` in commands.
- Tokens never in argv, logs, hosts.yml or errors. Tests assert this.
- `--json` field names are domain names, listed per command.
- Tests: BDD names ("given X, it Y"), command tests via `cmdtest`, keyring via
  `keyring.MockInit()`; assert behavior, not implementation.
- Code adapted from gh/glab keeps a header comment and a NOTICE entry.
- Conventional commits.
