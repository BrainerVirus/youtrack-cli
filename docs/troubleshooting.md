# Troubleshooting

## ytrack doctor

```sh
ytrack doctor                  # every check, with the fix for each problem
ytrack doctor --json           # the same for scripts and agents
ytrack doctor --host acme.youtrack.cloud   # only that host
ytrack doctor --fix            # apply the safe local repairs, after asking
```

Each check passes, warns or fails, and a warning or failure prints the exact
command or step that fixes it. The checks:

| ID | Checks |
| --- | --- |
| `ytrack.binary` | which ytrack runs: version, release or development build (a `go install` build lacks the release verifier and cannot upgrade itself), path, package manager, other copies on `PATH` (the first one wins) |
| `ytrack.version` | this version against the latest release in the cached daily check (no request) |
| `ytrack.upgrade` | whether the release notice and the background upgrade run (and what turned them off), the last background upgrade or failure, and its log, `auto-upgrade.log` |
| `files.config`, `files.state`, `files.cache` | each folder is readable and writable, or can be created; on Unix, that other users cannot read `hosts.yml` and `config.yml` (warn) or `credentials.yml` (fail) |
| `hosts.configured` | the logged-in hosts |
| `hosts.default` | the default host is set and logged in |
| `hosts.folder` | the host commands use in this folder, and why ([auth.md](auth.md#which-host-a-command-uses)) |
| `keyring` | the OS keyring answers (a failure when a host keeps its token there) |
| `token@<host>` | where the host's token comes from: the keyring, `credentials.yml` or `YTRACK_TOKEN` |
| `reachable@<host>` | the host answers |
| `version@<host>` | YouTrack Cloud or Server, and its version |
| `auth@<host>` | the host accepts the token (`/api/users/me`) |
| `clock@<host>` | this computer's clock is within 2 minutes of the host's |
| `language@<host>` | your YouTrack UI language, for information: ytrack sends `for:` as `Assignee:`, retries `issue command` with field names and accepts the names a localized UI shows, so any language works |
| `skill` | the [agent skill](agent-skill.md) copies are at this version |
| `completion` | the completion script of your login shell (zsh, bash or fish) is installed |

The host checks run at the same time. Each request gets `YTRACK_TIMEOUT`
per attempt (a Go duration such as `10s`; 5 seconds when it is not set) and
time for the retries of a failed read
([scripting.md](scripting.md#timeouts-and-retries)), so a slow first answer
never leaves a later check less than its full limit. They run for every
logged-in host meant for this folder; a host that `ytrack auth paths` ties to
other folders is neither contacted nor named, and the `hosts.configured`
line only counts it. `--all-hosts` checks those hosts too, and `--host`
checks only the host it names.

`--json` prints:

```json
{
  "checks": [
    {"id": "auth@acme.youtrack.cloud", "status": "fail", "summary": "the token is rejected (HTTP 401)", "fix": "create a new token and run `ytrack auth login --host acme.youtrack.cloud`"}
  ],
  "overall": "fail"
}
```

`status` and `overall` are `pass`, `warn` or `fail`; `fix` is empty for a
pass. `ytrack doctor` exits 0 when no check fails, warnings included, and 1
when one fails.

### --fix

`--fix` lists the repairs it can make and asks before making them; without a
terminal it needs `--yes`. It only:

- refreshes the skill copies in your home folder (`ytrack skill sync`);
- writes the completion script for your login shell where `install.sh` puts it;
- removes group and other access from the config files (`chmod 600`).

It never logs in or out, never changes `hosts.yml` and never touches a skill
copy inside a repository. The other fixes are printed for you to run.

## Upgrade fails: GitHub's API is rate-limited

```text
GitHub's API is rate-limited until 14:32; set GH_TOKEN (or log in with gh) and retry
```

GitHub's REST API allows 60 requests an hour per IP address without a token,
shared with every other tool on the machine or network. ytrack already falls
back to the github.com releases page when the API is rate-limited; this error
means that failed too. Set `GH_TOKEN` (any token, no scopes) or log in with
`gh auth login`, then run `ytrack upgrade` again, or wait until the time shown.
See [GitHub rate limits](install.md#github-rate-limits).

## Reporting a ytrack bug: ytrack feedback

```sh
ytrack feedback                                   # asks for the title, what happened and what you expected
ytrack feedback --title 'issue view crashes' --actual 'panic: nil map' --expected 'the issue' \
  --command 'ytrack issue view APP-1 --comments' --dry-run
ytrack feedback --kind idea --title 'a --since flag for issue list'
```

`ytrack feedback` writes a GitHub issue for ytrack itself: a title, the kind
(`bug`, `question` or `idea`, which sets the title prefix and label), what
happened and what you expected, the ytrack version, OS and architecture, the
failing command and the `ytrack doctor --json` report. Work data stays
private. Before anything is shown, every field is scrubbed:

| Found | Becomes |
| --- | --- |
| tokens (`perm:…`, `perm-…`, `Bearer …`, `token=…`) and long secret-like strings | `<token>`, `<secret>` |
| scp-style git remotes (`git@host:org/repo.git`) and `ssh://` URLs with a user | `<remote>` |
| e-mail addresses, whole | `<user>` |
| your home folder, in any case, slash or symlink form, and any `/home/x`, `/Users/x` or `C:\Users\x` | `~` |
| a home folder mangled into a folder name (`-home-you-work-app`), with the rest of that name | `~-<path>` |
| a path holding the current folder's name, in any form (`D:\src\app\…`), and that name or a project-like parent folder's under your home, as a word in any case or spelling (`acme-app`, `AcmeApp`, `ACME_APP`, `acmeapp`) | `<path>` |
| IPv4 and IPv6 addresses | `<ip>` |
| each logged-in YouTrack host (URL, host key, host name, a Cloud instance's name) | `<host-1>`, `<host-2>`, … |
| other `*.youtrack.cloud` and `*.myjetbrains.com` names | `<host>` |
| query strings, in a URL or not; URLs on other sites (except this repository's) and URLs with a user | `?<query>`; `<url>` |
| logins and full names, your OS user name (in any case) | `<user>` |
| the machine's host name with any domain after it (in any case) | `<machine>` |
| issue IDs in any case (`APP-123`, `app-123`), then project short names seen in them or in the project cache (any case from three letters on) | `<PROJ-N>`, `<PROJ>` |

Scrubbing cannot recognize what ytrack does not know: names of other people
and of saved searches in what you write stay as they are. Read the printed
issue before you send it.

The failing command keeps only its command and flag names, `--json` field
lists, `--limit` and other numbers; every other argument becomes `<arg>` (an
issue ID `<PROJ-N>`) and every other flag value `<value>`.

ytrack prints the exact issue on stdout, then asks before sending it; without
a terminal it sends only with `--yes`, and `--dry-run` only prints it. With
the [GitHub CLI](https://cli.github.com) logged in, it runs
`gh issue create -R BrainerVirus/youtrack-cli`; otherwise it opens a
prefilled new-issue page in your browser and prints its URL. When the URL
would be too long, the body goes to a file in the temp folder and ytrack
prints its path, to paste into the page.

Never report a security problem in a public issue: `--kind security` prints
the link to [report it privately](https://github.com/BrainerVirus/youtrack-cli/security/advisories/new)
and sends nothing.
