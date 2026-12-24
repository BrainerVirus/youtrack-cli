# ytrack

[![CI](https://github.com/BrainerVirus/youtrack-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/BrainerVirus/youtrack-cli/actions/workflows/ci.yml)
[![Vulnerabilities](https://github.com/BrainerVirus/youtrack-cli/actions/workflows/vulncheck.yml/badge.svg)](https://github.com/BrainerVirus/youtrack-cli/actions/workflows/vulncheck.yml)
[![Release](https://img.shields.io/github/v/release/BrainerVirus/youtrack-cli?sort=semver)](https://github.com/BrainerVirus/youtrack-cli/releases/latest)
[![Rust](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2FBrainerVirus%2Fyoutrack-cli%2Fmain%2Frust-toolchain.toml&query=%24.toolchain.channel&label=rust)](rust-toolchain.toml)
[![license: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/banner-dark.svg"><img src="docs/img/banner.svg" alt="ytrack, YouTrack from your terminal for people and coding agents: a departure board of commands, the host each goes to and its status" width="100%"></picture></p>

An unofficial command-line interface for JetBrains YouTrack (Cloud and
Server), in the style of `gh` and `glab`. Not affiliated with or endorsed by
JetBrains.

It reads, searches, creates and edits issues, comments with attachments,
links issues, applies YouTrack commands, tracks time, calls the raw REST API,
and ships an [agent skill](#agent-skill) that teaches coding agents to do the
same. It is one small, fast binary with no runtime to install, and it keeps
itself up to date with signed releases.

[How it works](https://brainervirus.github.io/youtrack-cli/): an animated,
illustrated tour of which host answers, how `--field` resolves, retries,
signed upgrades and the agent skill ([source](docs/how-it-works.html)).

<p align="center"><a href="https://brainervirus.github.io/youtrack-cli/teaser/"><img src="docs/teaser/cover.jpg" alt="Play the 23-second teaser: a paper ticket on a station bench, finished on Tuesday, looks up at the pigeon that landed on its head" width="640"></a></p>

## Install

Linux and macOS, no package manager or sudo needed (installs to `~/.local/bin`):

```sh
curl -fsSL https://raw.githubusercontent.com/BrainerVirus/youtrack-cli/main/install.sh | sh
```

Windows (PowerShell; installs to `%LOCALAPPDATA%\Programs\ytrack`):

```powershell
irm https://raw.githubusercontent.com/BrainerVirus/youtrack-cli/main/install.ps1 | iex
```

Or `brew install brainervirus/tap/ytrack`, or
`go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest`.

The scripts check the archive's SHA-256 against the release's checksums file
(and that file's cosign signature when `cosign` is installed) and install
shell completions. `go install` fetches the release on ytrack's first run.
Options, archives, verifying a download and upgrades:
[docs/install.md](docs/install.md).

## Log in

```sh
ytrack auth login
```

ytrack asks for your YouTrack URL (`acme.youtrack.cloud`, or a Server URL
such as `https://tools.acme.com/youtrack`) and opens your profile's
**Account Security** tab. Create a permanent token with the scope `YouTrack`
and paste it at the hidden prompt. The token goes to the OS keyring, never to
a command line. Scripted:
`ytrack auth login --host acme.youtrack.cloud --with-token < token.txt`.

Several instances? Tie each to your folders with `ytrack auth paths`; see
[docs/auth.md](docs/auth.md).

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/hosts-dark.svg"><img src="docs/img/hosts.svg" alt="A command run in ~/oss/acme/app goes to acme.youtrack.cloud, whose auth paths match that folder; work.youtrack.cloud is the default host; sandbox.youtrack.cloud, tied to other folders, is never contacted" width="720"></picture></p>

## Five-minute tour

```sh
ytrack auth status                                        # who you are, on which host
ytrack issue list --project APP --assignee me             # your open issues
ytrack issue list -q 'project: APP #Unresolved tag: regression'   # any YouTrack query
ytrack issue view APP-123 --comments
ytrack issue create --project APP --summary 'Login fails on Safari' --field Type=Bug
ytrack issue edit APP-123 --field 'Priority=Critical' --add-tag regression
ytrack issue comment APP-123 --body 'Fixed: ![](after.png)' --attach after.png
ytrack issue command APP-123 'State Fixed' --dry-run      # preview a YouTrack command
ytrack issue link APP-123 APP-7 --type 'depends on'
ytrack work-item add APP-123 --duration 1h30m --text 'Code review'
ytrack work-item report --since 2026-10-01                # your time per issue and per day
ytrack issue count 'project: APP #Unresolved'
ytrack api /users/me --fields login,fullName              # anything else
```

```text
$ ytrack issue list --project APP --assignee me
ID       SUMMARY                STATE        PRIORITY  ASSIGNEE  UPDATED
APP-124  Login fails on Safari  In Progress  Critical  jdoe      about 2 hours ago
APP-118  Export to CSV          Open         Normal    jdoe      about 3 days ago
```

For scripts and agents, commands take `--json <fields>`, `--jq` and
`--template` like `gh`:

```sh
ytrack issue list -q '#Unresolved' --json idReadable,summary --jq '.[].idReadable'
```

Every command's `--help` lists its flags and JSON fields, and a guessed flag
or command fails with a hint:

```text
$ ytrack issue list --limt 5
ytrack: unknown flag: --limt
did you mean --limit?

$ ytrack comments list APP-1
ytrack: unknown command "comments" for "ytrack"
did you mean 'ytrack issue comment list'?
```

## Agent skill

The `ytrack` [agent skill](skills/ytrack/SKILL.md) stops coding agents from
guessing `gh` flags or scraping the web page, and never has them handle your
token. Install it for Claude Code, Codex, Grok Build (Cursor), OpenCode,
VS Code and Pi:

```sh
ytrack skill install          # ~/.agents/skills and ~/.claude/skills, kept at ytrack's version
npx skills add BrainerVirus/youtrack-cli                  # or with skills.sh
```

[Workit](https://github.com/BrainerVirus/workit) installs it for the agents
it sets up. Details: [docs/agent-skill.md](docs/agent-skill.md).

## Upgrade

```sh
ytrack upgrade                 # to the latest release
ytrack upgrade --check         # only say whether a newer release exists
```

Upgrades check a cosign signature pinned to this repository's release
workflow and the archive's SHA-256 before replacing anything. ytrack also
upgrades itself in the background once a newer release is a day old; turn
that off with `auto_upgrade: false` in `config.yml` or
`YTRACK_NO_AUTO_UPGRADE=1`. Homebrew, Scoop and WinGet installs are left to
their package manager. See [docs/install.md](docs/install.md#upgrades).

ytrack was written in Go up to 0.10; an upgrade from there keeps your logins
and settings. What changes: [docs/install.md](docs/install.md#coming-from-the-go-version).

## Troubleshooting

```sh
ytrack doctor                  # checks the install, hosts, tokens and skill; prints each fix
ytrack doctor --fix            # applies the safe local repairs after asking
ytrack feedback                # reports a ytrack bug on GitHub, scrubbed of hosts, people and issue IDs
```

See [docs/troubleshooting.md](docs/troubleshooting.md).

## Reference

| Topic | |
| --- | --- |
| Login, tokens, several hosts, folder rules, CI | [docs/auth.md](docs/auth.md) |
| Issues: list, view, count, history, watchers, stars, votes, saved searches, create, edit, delete, comments, attachments, commands, links, tags, project fields | [docs/issues.md](docs/issues.md) |
| Time tracking (work items, time reports) | [docs/time-tracking.md](docs/time-tracking.md) |
| Raw REST API (`ytrack api`) | [docs/api.md](docs/api.md) |
| Output, JSON, exit codes, environment, config files, completion | [docs/scripting.md](docs/scripting.md) |
| Install, verify, upgrade, background upgrade | [docs/install.md](docs/install.md) |
| Agent skill | [docs/agent-skill.md](docs/agent-skill.md) |
| Troubleshooting (`ytrack doctor`, `ytrack feedback`) | [docs/troubleshooting.md](docs/troubleshooting.md) |
| How it works, an illustrated tour | [brainervirus.github.io/youtrack-cli](https://brainervirus.github.io/youtrack-cli/) ([source](docs/how-it-works.html)) |

Exit codes: 0 success, 1 failure (including usage errors), 2 cancelled,
4 authentication required.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) to build, test and release,
[AGENTS.md](AGENTS.md) for layout and conventions, and
[SECURITY.md](SECURITY.md) to report a vulnerability.

## License

MIT. Parts are adapted from [GitHub CLI](https://github.com/cli/cli) and
[gojq](https://github.com/itchyny/gojq) (MIT) and Go (BSD-3-Clause); see
[NOTICE](NOTICE).
