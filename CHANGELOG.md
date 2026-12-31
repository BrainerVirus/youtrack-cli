# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.11.2] - 2026-12-31

### Security

- On Linux, `zbus`, which ytrack reads and writes the keyring with, is updated to 6.10.0. Another program on the session bus could cut ytrack off from the keyring with one message (RUSTSEC-2026-0724, RUSTSEC-2026-0740).

## [0.11.1] - 2026-12-24

### Fixed

- A server that redirects a comment, an edit or a deletion (301, 302 or 303) is an error that says so. ytrack followed the redirect without what it was to write and reported success.
- `ytrack feedback` no longer hides harmless text such as `the token is utf8-encoded` and `JSESSIONID=null`, and is fast on a text with many cut-off keys.

## [0.11.0] - 2026-12-24

### Changed

- ytrack is now written in Rust. Commands, flags, output, exit codes, logins and settings stay the same, and `ytrack upgrade` or the background upgrade installs it like any other release. It is about a third of the size, uses about a third of the memory and spends about a quarter of the time on a list of issues: see Performance below. A few corner cases differ: see [Known differences](docs/design/rust-port.md#known-differences).
- `go install …/cmd/ytrack@latest` installs a small program that replaces itself with the signed release on its first run. From then on ytrack upgrades itself.
- `ytrack upgrade --version` refuses a release or a signature of another version than the one you name.
- `ytrack feedback` hides more private data: values of keys such as `my_token=` and `DB_PASSWORD=`, logins in `curl -u` and `.netrc`, `Authorization` and cookie headers, private keys, what follows `--password` or `password is`, tokens of GitHub, GitLab, Slack, AWS and other services, names of servers it was not told about, URLs with an IPv6 address, and known names or project keys next to a letter outside ASCII. Text such as `std::fs::read` and `max_token_count=4096` now stays.
- The agent skill tells an agent to load it before drafting a comment, so hours from the user's notes stay out, to leave a token file closed and every login to the user, to unlock a keyring that does not answer rather than log in again, and shows how `issue edit --json` prints what changed. It no longer repeats in its references what its main page says.

### Performance

0.10.1 (Go) against this release (Rust), Linux on Intel and AMD:

| | 0.10.1 | Now | |
|---|---|---|---|
| Download | 12.6 MB | 3.5 MB | 72% smaller |
| Installed | 20.8 MB | 7.6 MB | 63% smaller |
| Memory, `issue list` | 17.4 MB | 6.3 MB | 64% less |
| Memory, 2,000 issues | 18.9 MB | 6.7 MB | 65% less |
| `issue list` | 13.9 ms | 3.2 ms | 4 times as fast |
| `issue list --json`, every field | 13.8 ms | 3.4 ms | 4 times as fast |
| `issue list`, 2,000 issues | 35 ms | 15 ms | twice as fast |
| `--help` | 3.3 ms | 0.6 ms | over 5 times as fast |

| Installed on | 0.10.1 | Now | |
|---|---|---|---|
| Linux, ARM | 19.0 MB | 6.4 MB | 66% smaller |
| macOS, Apple silicon | 19.3 MB | 5.2 MB | 73% smaller |
| macOS, Intel | 20.9 MB | 6.1 MB | 71% smaller |
| Windows, Intel and AMD | 21.0 MB | 6.3 MB | 70% smaller |
| Windows, ARM | 19.0 MB | 5.5 MB | 71% smaller |

The times are ytrack's own, over HTTPS against a test server on the same machine. A real YouTrack adds the
network and its own time to answer, which are the same as before, so a command feels faster by less than this.
They are the middle one of three GitHub runners, each the median of 60 to 300 runs of `test/parity/bench.sh`.

### Fixed

- `issue activities` names what changed the same way whatever the instance's language: `State`, `tag`, `work`, `Depends on`. On a Spanish instance it printed `Estado`, `etiqueta`, `trabajo`, `Depende de`, so a script that selected a field by name found nothing.
- Periods such as an estimate are always shown in `w`, `d`, `h` and `m`, the units `--field` takes. A Spanish instance's `1s 2d 4h 30m` was printed as it came, and ytrack refused it when typed back.
- `timezone` in `config.yml` works on Windows.
- Ctrl-C at a question cancels at once; it used to take a second one.
- A description written in the editor for `issue create` or `issue edit` is no longer lost when YouTrack refuses it, the request fails or you press Ctrl-C: like a comment, it stays in a file and ytrack says where. The answers you type for `ytrack feedback` are kept the same way when the issue is not sent.
- An editor that fails or is stopped no longer takes the text with it, comments included: ytrack says which file has it. An editor that Ctrl-C ends always means `cancelled`, exit code 2.
- A folder rule of `auth paths` works for a folder whose name is not UTF-8.

## [0.10.1] - 2026-12-23

### Changed

- The agent skill says that hours never go in a comment unless the user asks for them: time goes in `work-item add`, with a one-line `--text`. Agents used to copy lines such as "Total time logged: 2h 15m" from the user's notes into the update.

## [0.10.0] - 2026-12-16

### Changed

- **Breaking:** `issue comment delete` now hides the comment (restorable) instead of removing it. Scripts that need it gone for good add `--permanent`.

### Fixed

- `issue comment delete` deletes a comment the way the YouTrack web UI does: it sets the comment's `deleted` flag, which hides it and can be undone, and needs only the Delete Comment permission (Delete Not Own Comment for someone else's comment). It used to remove the comment from the database, which ordinary project members may not do, so it failed with `HTTP 403 Forbidden` where the UI worked ([#130](https://github.com/BrainerVirus/youtrack-cli/issues/130)). `--permanent` removes it for good as before, and its confirmation says it cannot be undone. A 403 on either path names the missing permission. `--json` reports `id`, `issue`, `deleted` and `permanent`.

### Added

- `issue comment restore <id> <comment-id>` brings back a deleted comment.

## [0.9.3] - 2026-12-11

### Fixed

- `issue download` from a host that sends no response headers within `YTRACK_TIMEOUT` reports `GET <url>: request timed out after 60s (YTRACK_TIMEOUT)`, like a stalled download, instead of the transport's raw header-timeout error.
- `ytrack feedback` no longer hides a plain word that follows `token:`, `password=`, `secret:` or `api_key:` in what you write: "the token: GET /api/issues" stays as is instead of becoming "the token: <secret> /api/issues". HTTP verbs, `Bearer`/`Basic` and empty markers (`none`, `null`, `required`, ...) are kept; any other value after those words is still replaced by `<secret>`.

## [0.9.2] - 2026-12-10

### Fixed

- `ytrack upgrade` and the daily release check survive GitHub's API rate limit (60 requests an hour per IP address without a token): they send `GH_TOKEN`, else `GITHUB_TOKEN`, else the GitHub CLI's token (`gh auth token`, only from `ytrack upgrade` and its detached runs, never from the check a command runs alongside itself), over https to `api.github.com` only and never across a redirect to another host. When the API is rate-limited anyway, ytrack reads the latest tag from the `github.com/BrainerVirus/youtrack-cli/releases/latest` redirect and downloads the release from `releases/download/<tag>/`, with the same signature, checksum and smoke-test checks; the background upgrade still waits until a release is a day old. If that fails too, the error says when the limit resets and to set `GH_TOKEN` ([docs](docs/install.md#github-rate-limits)).
- An issue URL pasted without its scheme (`acme.youtrack.cloud/issue/APP-123`) is accepted and selects its host, as https or the logged-in host's own scheme; text that is not a host name followed by an issue path is still rejected.
- `issue download` that receives nothing for `YTRACK_TIMEOUT` reports `GET <url>: request timed out after 60s (YTRACK_TIMEOUT)`, like every other request, instead of `download stalled`.
- `ytrack doctor` gives each request `YTRACK_TIMEOUT` per attempt and time for its retries, instead of one `YTRACK_TIMEOUT` for all of a host's checks: on a slow host a check no longer fails, or reads `UI language unknown`, because the checks before it used the time up. With `YTRACK_TIMEOUT` unset, each request is limited to 5 seconds, as the host was. A read is no longer retried when the wait plus one more attempt would pass a deadline (a paginated walk's or the doctor's), so a retry is never cut short.
- Docs: the README banner is readable on a phone: a narrower layout with larger text (at least 9 px where GitHub draws it 358 px wide, which a test checks), and a two-row departure board.
- The agent skill says again that `work-item add --type` takes a type's ID as well as its name (IDs work in any UI language) and that an unknown value lists each name with its ID.

## [0.9.1] - 2026-12-10

### Changed

- The real-instance test suite (`make it`) refuses the hosts listed in `YTRACK_IT_DENY_HOSTS` (comma-separated, case-insensitive substrings, set in your shell profile) instead of a built-in host name; `YTRACK_IT_ALLOW_HOST` still cannot allow one ([docs](docs/integration-tests.md#protect-your-work-instance)).
- go.mod retracts v0.1.0 through v0.9.0, whose tags were re-pointed when the history was rewritten: `go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest` resolves to v0.9.1 or later, and pinning an older version warns that it is retracted. Release binaries and `ytrack upgrade` are unaffected.

### Fixed

- `ytrack doctor` no longer warns about a non-English YouTrack UI: since 0.9.0 ytrack sends `for:` as `Assignee:`, retries `issue command` with field names and accepts localized names, so the UI language check passes and reports the language for information.

## [0.9.0] - 2026-12-10

### Added

- Docs: [How it works](https://brainervirus.github.io/youtrack-cli/), an animated, illustrated tour published with GitHub Pages ([source](docs/how-it-works.html)): which host answers, how `--field` resolves, searches that work in any UI language, retries and time limits, signed upgrades with the embedded verifier, and the agent skill with `ytrack doctor` and `ytrack feedback`. The README gets a banner and a "which host answers" diagram, `docs/issues.md` a "how --field resolves" one, and the repository a social preview card (`docs/img/social-preview.png`, from `social-preview.html`). The docs drift test now also checks the commands the tour quotes.
- Skill copies in `~/.grok/skills` (Grok Build) and `~/.copilot/skills` (VS Code/Copilot) are picked up; the docs name Grok Build (Cursor) and VS Code (Copilot) among the agents.
- `ytrack doctor` checks which ytrack runs (version, build, other copies on `PATH`), the cached latest release and the background upgrade, the config, state and cache folders and file permissions, the logged-in and default hosts, the host this folder uses and why, the OS keyring, the agent skill copies and shell completion; for each host meant for this folder it checks, at once and within `YTRACK_TIMEOUT`, the token's source, that the host answers and accepts the token, its YouTrack version, the UI language (a non-English one translates keywords) and the clock. Every warning and failure prints its fix; `--json` prints `{checks: [{id, status, summary, fix}], overall}`; `--fix` refreshes skill copies, installs completion and tightens file permissions after confirmation (`--yes` in scripts). A host tied to other folders is never contacted or named without `--all-hosts`.
- `ytrack feedback` writes a GitHub issue for ytrack (title, `--kind bug|question|idea`, `--actual`, `--expected`, version, OS, the failing `--command` and the `ytrack doctor --json` report), scrubbed of the home folder (any case or form), user and machine names, every YouTrack host, logins, e-mail addresses and names, git remotes, IP addresses, paths holding the current folder's name, issue IDs and project keys, tokens and query strings. It prints the exact issue and sends it only after you confirm (`--yes` without a terminal, `--dry-run` to only print): with `gh issue create` when the GitHub CLI is logged in, else through a prefilled new-issue page. `--kind security` points at the private advisory form instead.
- `issue view --comments N` shows the latest N comments (`--comments=N` too; `--comments 0` none) and limits `--json comments` the same way; `--comments` alone still shows the latest `--comments-limit` (10). `--limit` on `issue view` suggests `--comments N` or `ytrack issue comment list <id> --limit N`. Agents tried both.
- `issue link <id>` with no target and no `--type` lists the issue's links of every type, as `--list` does; `issue link list <id>`, the verb agents guessed, lists them too and prints the real command on stderr.
- The agent skill runs `ytrack doctor --json` on an error it cannot explain and passes on the fixes; it offers `ytrack feedback` for a ytrack bug and sends it only when you agree. A new skill bench case, `doctor-keyring`, measures it.
- ytrack works the same whatever the instance's language. `issue list -q` and `issue count` send the search keyword `for:` as `Assignee:` (`for: -me` as `Assignee: -me`; on a non-English instance `for: me` silently matched nothing); `issue command` retries a command YouTrack rejected with `for <user>` as `Assignee <user>` and `in <project>` as `Project <project>`, trying `for` alone, then `in` alone, then both, and applies once the first rewrite YouTrack parses in every part (so `State In Progress for me` keeps the `In` of `In Progress`). `--field` and `issue link`/`unlink --type` accept the names the UI shows in the instance's language (`Estado=En curso`, `depende de`) as aliases of the canonical ones, which are always sent. Each rewrite or alias prints a `note:` line; an alias that is also another field's, value's or link's own name is refused naming both ([docs](docs/issues.md#keywords-and-languages)).

### Changed

- The agent skill sends agents to `issue view --comments N`, `issue comment list` and `issue download` instead of curling the REST API, drops the language-specific advice that ytrack now handles itself, and teaches the new hints (did you mean, --field matching, the host hint, query 400 and --silent 403).
- `issue vote` and `issue unvote` write the vote through the REST API (`voters.hasVote`) instead of applying YouTrack's `vote` command, so no command word is involved; a vote on an issue you reported says that you are its reporter.
- The agent skill registry now adopts unrecorded ytrack skill copies on every run, not only the first, so a copy installed later (for example by `npx skills add`) is kept up to date; an older ytrack never lowers the synced version unless forced, and saves take the registry lock.
- Reads (`GET`, `HEAD`) are retried up to 3 attempts on 429, 502, 503, 504 or a connection failure before any response, honoring `Retry-After` up to 30 s, with a jittered backoff otherwise; `--debug` logs each retry. Writes are never retried.
- Ctrl-C or SIGTERM cancels any command's requests in flight, prints `cancelled` and exits 2 (it was only handled by `issue download`); a second Ctrl-C ends ytrack at once.
- `issue create` and `issue edit` resolve `--field` names and values in one place: a field name that differs only in separators or a plural ending (`Assignee` for `Assignees`, so `--assignee` works there too), a value with another dash or without a trailing part that starts at a space, comma or dash (`--field "Iteration=Nov 30 – Dec 13"` for `Nov 30 – Dec 13, 2026`, never `2.1` for `2.1.5`), and a user's e-mail or full name are used when they match exactly one, with a `note:` line on stderr. A name or value that matches several is refused listing them, and one that is only close gets `did you mean …?`; ytrack never guesses. `issue command` errors suggest the field and the `--field` write when a command starts with a near miss of a field name.
- Startup: `ytrack` no longer links sigstore-go. Release signatures are verified by `ytrack-verify`, a helper built from the same module that release builds embed and run only during `ytrack upgrade`, with the same checks (Fulcio chain, transparency log or timestamp, SCT, tag-only workflow identity). Every other command initializes 144 packages instead of 286: `ytrack --version` takes about half the time (~6.5 vs ~13 ms here), max RSS drops from 22 to 11.4 MB, and the binary from 23.9 to 21.3 MB. The release archives and install scripts are unchanged ([design note](docs/design/upgrade-verifier.md)).
- Startup and size: `ytrack` no longer links sprig (and semver, decimal, goutils, cast with it) for `--template`; the five sprig functions gh's templates offer (`contains`, `hasPrefix`, `hasSuffix`, `regexMatch`, `replace`) are now ytrack's own, with the same results and errors. The scrubbing patterns of `ytrack feedback` compile when it runs, not at every start. Together: 10 fewer package inits and 45% less memory allocated before any command runs, binary 0.8 MB smaller (21.7 to 20.9 MB), max RSS 13.9 to 13.2 MB, about 15% less CPU for `ytrack --version`.
- A binary built from source (`go install`, plain `go build`) has no embedded verifier, so it no longer upgrades itself: `ytrack upgrade` prints the `go install …@latest` command and no background upgrade starts.

### Fixed

- A development build no longer checks for releases or upgrades itself: a `make build` binary stamped `0.8.0-12-gabc1234`, `0.8.0-dirty` or `+dirty` counted as a release, so the background upgrade replaced it with the latest release. Only `X.Y.Z` (or a prerelease such as `X.Y.Z-rc.1`) is a release; `ytrack upgrade` refuses to replace a development build unless `--version` names the release to install.
- A 403 to `issue command --silent` now says nothing was changed, names the project whose *Apply Commands Silently* permission is missing, and prints the exact command to run without `--silent` (issues, command, `--comment` and `--host` kept), or to ask that project's admin for the permission.
- `issue list` with a query YouTrack cannot parse (HTTP 400) now ends the error with the `ytrack issue list -q '<query>' --query-assist` command for it, as `issue count` does. A 400 an agent blamed on `ytrack api /users --paginate` came from such a query in the same shell line; `api --paginate` keeps `fields` and `query` on every page (now tested), and on an endpoint that returns no array it names the path and says to drop `--paginate`.
- A pasted issue URL on a logged-in host whose `auth paths` tie it to other folders is refused before any request, with how to use it (`--host <host>` or `ytrack auth paths add '<dir>/**' --host <host>`); it used to send the request there.
- An issue key not found on the host the folder rule or the default host picked, while a logged-in host tied to other folders by `auth paths` may own it, now ends with how to pick another host (`--host <host>` or `ytrack auth paths add '<dir>/**' --host <host>`) instead of only naming the host it tried; the fenced host is still never probed or named.
- A multi-value `--field` value can contain a comma (`--field "Sprint=Nov 30 – Dec 13, 2026"`): pieces that together name one of the field's values stay one value, and `\,` escapes a comma for fields whose values ytrack can't list (#85).
- An unknown command names the real one: `ytrack comments list` -> `did you mean 'ytrack issue comment list'?`, `ytrack time` -> `ytrack work-item`, `ytrack log` -> `ytrack work-item add`, `ytrack project list` -> the `ytrack api /admin/projects` call, and typos (`issu list`) the command they are close to, also on `ytrack help <topic>`. Usage errors are one typed error (`clierr.Usage`) carrying the suggestions, so a flag typo still says `did you mean --limit?`; cobra's multi-line `Did you mean this?` block becomes the same one-line form. Found in agent transcripts: agents guessed these verb layouts.
- The daily release check no longer slows commands down when GitHub is reachable but does not answer: every command used to wait 300 ms for it and try again on the next run. A check still running a few milliseconds after the command is now recorded as the day's check and finished by a detached `ytrack upgrade --refresh`, so the next run reads the result and no run asks again that day.
- A `Retry-After` too large to hold in nanoseconds (such as `18446744074`) no longer wraps round to a sub-second wait and a retry: like any value over 30 s, ytrack reports the answer at once. A signed value (`+5`) is not a `Retry-After`.
- A request that runs out of `YTRACK_TIMEOUT` always fails with `<METHOD> <url>: request timed out after <limit> (YTRACK_TIMEOUT)` and exits 1, wherever the limit struck (waiting for headers or reading the body); it used to show whichever of Go's texts won the race, sometimes a bare `context deadline exceeded`.
- `--field` value matching no longer writes a value that only starts with the text typed past a dash, comma or symbol: `v1` is not `v1-rc`, `2.1` not `2.1 – 2.2` or `2.1—2.2`, `Fixed` not `Fixed-(QA)` or `Fixed,(QA)`, `Release 1` not `Release 1-/hotfix`. The value must go on with a space, a spaced dash or a comma and a space, then a letter or digit, and a typed version (`2.1`, `v1`) only takes the comma (`3.0` for `3.0, 2026`); the rest are suggested. For element names a comma without a space after it still always separates two values (`A,B` is `A` and `B`, never `A, B`); for users `Doe,Zed` now behaves like `Doe, Zed` (one user, or refused when each piece is also a login, and then `doe,zed` names the logins) instead of writing the logins `doe` and `zed`, and `did you mean` lists each candidate once, keeping logins that differ only by case apart.
- `YTRACK_TIMEOUT` (a Go duration such as `30s` or `2m`, default `60s`) sets the time limit for each HTTP request, including the wait for response headers; a paginated walk stops after 10 times that ([docs/scripting.md](docs/scripting.md#timeouts-and-retries)).

### Security

- Built with Go 1.27.5 (security fixes to encoding/json, mime and net/http) and golang.org/x/net 0.64.0 (HTTP/2 trailer CVE-2026-97047); grpc 1.85.1. Dependencies updated: go-gh 2.17.1, sigstore-go 1.4.1, sigstore 1.11.4, rekor 1.6.5, go-tuf/v2 2.6.0, x/crypto 0.60.0; release tooling goreleaser 2.20.6, cosign 3.1.6 and cosign-installer 4.1.4 (security fixes).

## [0.8.0] - 2026-11-25

### Added

- `work-item report` sums your (or `--author`'s) time across issues per issue, per day and in total, with `--since`, `--until`, `--project` and `--json`. New issue reads: `issue count <query>` (waits while YouTrack is still counting), `issue activities` (history, `--category`), `issue watchers`, and `query list` (saved searches). `issue vote`/`unvote` apply YouTrack's commands and `issue watch`/`unwatch` set the star through the REST API (`watchers.hasStar`, so they work in any UI language); all four read the issue back and exit 1 when the state did not change. `issue command --assist` and `issue list --query-assist` (text or `--json`) show YouTrack's completions (#49).
- `tag list`, `tag create <name>` and `project fields <project>` (name, type, required, default, values; `--json`); a missing `--tag` now points at `ytrack tag create` and an unknown `--field` at `ytrack project fields` (#49).
- `issue delete` and `issue comment list|edit|delete` (with `issue comment add` as an explicit form of `issue comment`); deletes ask on a terminal and need `--yes` in scripts; comment edit takes `--body`, `--body-file` or the editor and sends nothing for unchanged text (#49).
- `auth paths add <glob>...` and `auth paths remove <glob>...` (with `--host`) take globs as arguments; `--add`/`--remove` still work (#39).
- `issue view --json comments` lists each comment's attachments (`attachments: [{name, id, size, mimeType}]`) (#39).

### Changed

- The OpenAPI contract records the attributes ytrack writes, and the weekly check fails when the spec marks one readOnly; it also runs against a YouTrack Cloud instance and summarizes upstream changes against a recorded snapshot without failing (#52).

### Fixed

- A Go pseudo-version or `+dirty` build (a plain `go build` or `go install` at a commit) no longer counts as a release, so it never rewrites the installed agent skill copies.
- `issue download` saves names Windows cannot hold under a safe name (`NUL.txt` as `_NUL.txt`, `a. ` as `a__`, `a?b` as `a_b`) (#39).
- Ctrl-C during `issue download` removes the partly written file and exits 2 (#39).
- `issue download` refuses an attachment URL outside the service URL's origin or with a user name or password, and a redirect to another host or from https to http (#39).
- `issue create` reads the new issue back and exits 1 naming any custom field YouTrack did not apply, still printing the new issue's ID and URL (#39).
- `issue create` and `issue edit` check period fields set by command (such as Estimation) under the instance's work schedule when it can be read (administrator role), and a conservative rule otherwise (#39).

## [0.7.2] - 2026-11-25

### Fixed

- In a linked git worktree kept outside the repository's folder, ytrack now picks the host whose `auth paths` match the repository's main checkout instead of the default host, and the issue-key rescue uses that host too; `auth status --json resolvedBy` reports it as `path (main checkout)`. The main checkout is read from the worktree's `.git` file, with no git binary needed (#63).

## [0.7.1] - 2026-11-25

### Changed

- The README is now a short start (install, login, a five-minute tour, the agent skill) and the reference lives in `docs/`: auth and hosts, issues, time tracking, the REST API, scripting (output, JSON, exit codes, environment, files), install and upgrades, and the agent skill. Every page covers the 0.6 and 0.7 features, and a test checks every `ytrack` command and flag quoted in the README and `docs/` against the command tree.
- `ytrack --help` lists every environment variable ytrack reads (`YTRACK_CACHE_DIR`, `YTRACK_NO_AUTO_UPGRADE`, `CLICOLOR_FORCE`), and says `YTRACK_NO_UPDATE_NOTIFIER` also stops the release check and the background upgrade.

### Fixed

- `work-item edit --help` no longer calls `--date auto` the default; an edit without `--date` keeps the day.

## [0.7.0] - 2026-11-21

### Added

- `issue link` and `issue unlink` add, list (`--list`) and remove links between issues by the link type's own phrase (`--type 'depends on'`), the same in every UI language, so agents no longer need the localized `issue command 'link …'`; `issue link --list-types` lists each type's phrases (#48).

### Changed

- Dependencies updated: spf13/pflag 1.1.0, sigstore timestamp-authority 2.2.1 and rekor 1.6.1 (stricter release-signature verification), x/crypto 0.59.0, grpc 1.85.0; release tooling goreleaser 2.20.2 and cosign-installer 4.1.3. Help now shows bool flags as `--flag[=true|false]`, and a bad typed flag value says e.g. `must be an integer`.
- A usage error names the flag you were probably after: an unknown flag suggests close ones (`--limt` -> `did you mean --limit?`, `--limit` on `issue view` -> `--comments-limit`), and a number after a flag that takes no value says so (`--comments 12` -> `for a number use --comments-limit 12`). Found with the skill bench: weak models guess flags.
- `work-item add` and `work-item edit` take a work item type's id in `--type` as well as its name, so the same command works on instances in any language; an unknown type lists each valid name with its id (#53).
- `--jq` or `--template` without `--json` now uses every `--json` field instead of failing, as `ytrack api --jq` already did (#53).
- The agent skill's SKILL.md is 34% smaller and leads with "never guess a flag, run --help first"; rare host and attachment detail moved to references. Measured with a new local weak-model bench (`go run ./bench`, never in CI): Haiku 4.5 and Haiku 5.5 now pass all 10 cases (from 87% and 93%) with about 7% fewer input tokens.

### Fixed

- `ytrack skill sync` keeps a copy installed by a newer ytrack (reported as `kept`) instead of downgrading it; `--force` rewrites it at this version (#53).
- `ytrack skill list` reports a copy installed by a newer ytrack as `newer` (this ytrack leaves it alone) instead of `stale`, and no longer suggests a `skill sync` that would downgrade it (#53).
- `issue link` names a missing target issue (`issue DEMO-999 not found on <host>`) instead of YouTrack's raw HTTP 400 in the instance's language (#62).
- `ytrack api` says on stderr when YouTrack returned only `$type` and `id` because the request named no `--fields`, instead of printing an empty `--jq` result silently (#53).
- A command YouTrack rejects with HTTP 400 in `ytrack issue command` now says nothing was changed and prints the `--dry-run` line that shows how YouTrack parses each part (#53).
- `--field` on `issue create` and `issue edit` refuses a value for a version, build, enum or owned field whose bundle has no values yet, naming the field, instead of sending it and showing YouTrack's raw localized HTTP 400 (#50).
- `ytrack api` refuses `-f`/`-F` without `-X` when every parameter only reads (`query`, `fields`, `customFields`, `$top`, `$skip`) instead of sending a POST, which on `/issues` creates an issue; add `-X GET` to read or `-X POST` to send the POST (#51).

## [0.6.2] - 2026-11-19

### Fixed

- `issue list --assignee me` lists your issues on a non-English instance: ytrack sends `Assignee: <your login>` (the login `auth login` saved, or `/api/users/me` with `YTRACK_TOKEN`) instead of the `for:` keyword, which YouTrack translates and which then matched nothing. Every `--assignee` value now uses the `Assignee` field. `me` matches in any case, and when YouTrack rejects the search (400) the error asks whether the `--assignee` value is a login.
- Errors no longer end with `try --host <other host>`. A not-found issue key suggests other hosts only when the folder rule or the default host picked the host (no `--host`, issue URL, `YTRACK_HOST` or `YTRACK_TOKEN`), the picked host lacks the key's project and two or more other logged-in hosts have it; when exactly one has it, ytrack still switches to it and says so. A host whose `auth paths` fence it to other folders is never probed, switched to or named. A 400, 401, 403 or 5xx never suggests a host.

## [0.6.1] - 2026-11-18

### Fixed

- `issue comment --attach` uploads each file straight to the comment, so YouTrack Cloud shows the files on the comment (linking issue attachments to a comment by id is silently ignored). When YouTrack keeps a file on the issue but the comment still shows it, the command exits 0 with a warning; it exits 1 only for a file that is neither attached nor shown, and says never to run the command again because the comment already exists. `--json` reports each file's state (comment, issue or failed).

## [0.6.0] - 2026-11-18

### Added

- ytrack upgrades itself in the background once a newer release is a day old, also when only agents run it (no terminal, `--json`), with the same signature and checksum checks plus a `ytrack version` smoke test, then refreshes its agent skills. A failed background upgrade backs off (1, 2, 4, then 8 days) and is reported on the next terminal run. Turn it off with `auto_upgrade: false` or `YTRACK_NO_AUTO_UPGRADE=1`; it never runs in CI, for dev builds or for Homebrew, Scoop and WinGet installs.
- `ytrack skill install` with no `--dir` installs the agent skill into `~/.agents/skills` and `~/.claude/skills`, and ytrack remembers every directory it installed into. `ytrack skill list`, `ytrack skill sync` and `ytrack skill uninstall --dir` manage them. Existing copies are adopted on first run.
- The first run of a newer ytrack refreshes every remembered home-level skill copy, so no copy is older than the binary; an older ytrack never rewrites a newer copy, and copies inside a repository stay manual.

### Changed

- The daily release check now also runs without a terminal and under `--json`, so agent-only use learns about new releases.
- Each GitHub release's notes now start with its section of this changelog.

### Fixed

- Concurrent `ytrack skill install` runs into one directory no longer fail or leave temporary directories behind, on Windows too.

## [0.5.4] - 2026-11-17

### Added

- `ytrack issue attachments <ID>` lists an issue's attachments, including those on comments, and `ytrack issue download <ID> [<name|id>...] [-o <dir>]` downloads them through the issue's host, so agents no longer fetch signed URLs with a raw token. It never overwrites without `--clobber` and exits 1 naming each file that failed.

## [0.5.3] - 2026-11-17

### Fixed

- `--field Type=Task` and other custom fields resolve when the project's settings are hidden from your account, and `issue edit` reads the issue back and exits 1 naming any field YouTrack did not change.

## [0.5.2] - 2026-11-17

### Fixed

- ytrack uses the logged-in host that owns an issue key when the folder or the default host picks one without that project, and says so on stderr; API errors name the host that answered and the other hosts to try.

## [0.5.1] - 2026-11-17

### Fixed

- `issue comment --attach` uploads each file to the issue and links it to the comment, so attached images show; it exits 1 naming any file that did not attach.

Releases before 0.5.1 are described in their [GitHub release notes](https://github.com/BrainerVirus/youtrack-cli/releases).
