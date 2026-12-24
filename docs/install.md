# Installing and upgrading ytrack

## Install scripts

| Platform | Command | Installs to |
| --- | --- | --- |
| Linux, macOS | `curl -fsSL https://raw.githubusercontent.com/BrainerVirus/youtrack-cli/main/install.sh \| sh` | `~/.local/bin/ytrack` |
| Windows | `irm https://raw.githubusercontent.com/BrainerVirus/youtrack-cli/main/install.ps1 \| iex` | `%LOCALAPPDATA%\Programs\ytrack\ytrack.exe` |

Neither needs a package manager, sudo or administrator rights. Each script:

1. detects the OS (`uname -s`) and CPU (`uname -m`; on Windows the OS
   architecture), amd64 or arm64. A macOS shell running under Rosetta gets the
   native arm64 build;
2. finds the latest release (or `YTRACK_VERSION`) and downloads
   `ytrack_<version>_checksums.txt`;
3. when `cosign` is on `PATH`, downloads `ytrack_<version>_checksums.txt.sigstore.json`
   and runs `cosign verify-blob` with the release workflow identity (below).
   A failed check stops the install. Without cosign it says so and goes on
   with the checksum alone;
4. downloads `ytrack_<version>_<os>_<arch>.tar.gz` (`.zip` on Windows) and
   stops unless its SHA-256 matches the line in the checksums file;
5. copies the binary next to the target and renames it into place, then
   prints how to add the directory to `PATH` if it is missing;
6. deals with [shell completions](#shell-completions): `install.sh` installs
   them, `install.ps1` prints the line to add to your profile.

Environment:

| Variable | Meaning |
| --- | --- |
| `YTRACK_VERSION` | release tag to install, e.g. `v0.3.0` (default: latest) |
| `YTRACK_INSTALL_DIR` | target directory |
| `YTRACK_NO_COMPLETIONS` | `1` skips the shell completions (on Windows, the instructions) |
| `YTRACK_RELEASES_URL` | download root, default `https://github.com/BrainerVirus/youtrack-cli/releases` (files under `download/<tag>/`) |
| `YTRACK_RELEASES_API_URL` | API root, default `https://api.github.com/repos/BrainerVirus/youtrack-cli` (reads `releases/latest`) |

The last two exist for mirrors and for the scripts' tests (`scripts/install_test.go`
runs both scripts against a fake release mirror; the PowerShell test runs where
`pwsh` is installed).

## Other ways to install

```sh
go install github.com/BrainerVirus/youtrack-cli/cmd/ytrack@latest
```

Or download an archive for your platform (Linux, macOS, Windows; amd64 or
arm64) from the [releases page](https://github.com/BrainerVirus/youtrack-cli/releases),
unpack it and put `ytrack` on your `PATH`. Archives also contain shell
completions for bash, zsh and fish; check the download as
[below](#verifying-a-download). The Linux builds are static, so they also run
on Alpine and on old distributions.

ytrack is written in Rust, which `go install` cannot build. The Go command
installs a small program instead, and the first time you run it, it downloads
the release of the same version, makes the same checks as
[`ytrack upgrade`](#upgrades), replaces itself and runs your command. It says
so in one line on stderr. If that fails (no network, a folder it cannot write,
a version published a few minutes ago) it changes nothing, and the next run
tries again. From then on it is an ordinary ytrack that upgrades itself. On a
system without a release (FreeBSD, 32-bit) it says so; build from source there.

From a clone, `make build` writes `bin/ytrack`
([CONTRIBUTING.md](../CONTRIBUTING.md#set-up) lists what it needs). A binary
from a commit that is not a release tag (`0.7.0-3-gabc1234`, `-dirty`) is a
development build: it never checks for or installs releases.

## Coming from the Go version

ytrack was written in Go up to 0.10. `ytrack upgrade` and the background
upgrade install the Rust version like any other release. The commands, flags,
output and exit codes are the same, and your logins, settings, shell
completions and agent skill copies stay as they are. For a `go install` copy,
run the `go install` command above once more.

What you may notice:

- It is faster and smaller. `issue list` over HTTPS takes about half of the
  time ytrack itself needs, and on Linux the binary and the memory it uses are
  about a third of the Go version's.
- `timezone` in `config.yml` works on Windows, where the Go version did not
  find the zones.
- `ytrack upgrade --version` insists on the release you name: it refuses the
  signature, or the answer from GitHub, of another one.

The rest are corner cases: stricter TLS, proxy and redirect rules, HTTP/1.1
instead of HTTP/2, and details of some `--jq` functions. The full list is in
[Known differences](design/rust-port.md#known-differences). If ytrack stopped
working with your server after the upgrade, look there first.

To go back, run `ytrack upgrade --version v0.10.1`. Turn off the
[background upgrade](#background-upgrade) too, or it installs the latest
release again.

## Shell completions

`install.sh` reads your login shell from `$SHELL` and copies the matching
script from the release archive (no root needed):

| Shell | Installed to | Enabling it |
| --- | --- | --- |
| zsh | the first writable `$fpath` directory under your home, else `${XDG_DATA_HOME:-~/.local/share}/zsh/site-functions/_ytrack` | in a `$fpath` dir: nothing. Otherwise add `fpath=(~/.local/share/zsh/site-functions $fpath)` and `autoload -Uz compinit && compinit` to `~/.zshrc`, before any other `compinit` |
| bash | `${XDG_DATA_HOME:-~/.local/share}/bash-completion/completions/ytrack` | loaded by bash-completion (v2) in new shells; without it, add `. ~/.local/share/bash-completion/completions/ytrack` to `~/.bashrc` |
| fish | `${XDG_CONFIG_HOME:-~/.config}/fish/completions/ytrack.fish` | nothing: fish loads it in new shells |

The script prints the path it wrote and the enabling step. For another shell,
or to install by hand, generate the script with `ytrack completion`:

```sh
ytrack completion zsh > ~/.local/share/zsh/site-functions/_ytrack
ytrack completion bash > ~/.local/share/bash-completion/completions/ytrack
ytrack completion fish > ~/.config/fish/completions/ytrack.fish
```

On Windows, `install.ps1` prints the line to add to your PowerShell profile
(`$PROFILE`; create it with `New-Item -ItemType File -Force $PROFILE`):

```powershell
ytrack completion powershell | Out-String | Invoke-Expression
```

Completion covers commands and flags, `--json` field names, issue IDs (the 50
most recently updated unresolved issues, narrowed by project once you type
`APP-`, shown with their summaries) and `--project` short names. Issue and
project suggestions ask the logged-in host and give up after 2 seconds; with
no login they suggest nothing.

## Verifying a download

Every release from v0.2.0 on has `ytrack_<version>_checksums.txt` and a
Sigstore bundle `ytrack_<version>_checksums.txt.sigstore.json`. The bundle is a
cosign keyless signature made in GitHub Actions by `.github/workflows/release.yml`:

- OIDC issuer: `https://token.actions.githubusercontent.com`
- certificate identity: `https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@refs/tags/<tag>`
  (only release tags: a manual rerun of the workflow is dispatched from the tag, so it signs
  with the same identity; `ytrack upgrade` and the install scripts refuse any branch ref)

```sh
cosign verify-blob \
  --bundle ytrack_0.3.0_checksums.txt.sigstore.json \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-identity https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@refs/tags/v0.3.0 \
  ytrack_0.3.0_checksums.txt
sha256sum --check --ignore-missing ytrack_0.3.0_checksums.txt      # Linux
shasum -a 256 --check --ignore-missing ytrack_0.3.0_checksums.txt  # macOS
```

On Windows, compare `Get-FileHash ytrack_0.3.0_windows_amd64.zip` with the
line in the checksums file.

## Upgrades

```sh
ytrack upgrade                  # latest release
ytrack upgrade --check          # report only; changes nothing
ytrack upgrade --version v0.3.0 # a given release (also older ones)
```

`ytrack upgrade` downloads the checksums file and its bundle first and
verifies the signature itself, with
[sigstore-verify](https://github.com/sigstore/sigstore-rust) and without cosign
installed ([design note](design/rust-port.md#signature-verification)). The
checks: the certificate must chain to Sigstore's public Fulcio CA at a time
attested by the public Rekor log (v1 or v2) or a signed timestamp, carry a
certificate transparency SCT, match the log entry, sign the checksums file's
SHA-256, and name the issuer and workflow identity above for the tag of the
release being installed (never a branch or another tag). The trusted root comes from Sigstore's TUF
repository, so key rotations need no ytrack release; its metadata is cached
in `ytrack/sigstore-tuf` under the user cache directory (`~/.cache` on Linux,
`~/Library/Caches` on macOS, `%LOCALAPPDATA%` on Windows).
Then it downloads the archive, checks its SHA-256 against the verified
checksums, writes the new binary next to the running one, runs its
`ytrack version` (it must exit 0 and name the release) and renames it over
the running one. On Windows the running `ytrack.exe` is first renamed to
`ytrack.exe.old`, which the next upgrade deletes. Any failed check refuses the
upgrade and leaves the installed binary as it was. After an upgrade, the new
binary runs `ytrack skill sync` to refresh the agent skill copies it
installed; a release without that command skips it silently. One upgrade runs
at a time: each holds `upgrade.lock` in the state directory (a lock older than
30 minutes is taken to be left by a crash).

If the Sigstore trusted root cannot be fetched (often a proxy blocking
`tuf-repo-cdn.sigstore.dev`), the upgrade is refused with an error naming the
TUF repository; set `HTTPS_PROXY` so ytrack can reach it.

Each file is fetched from its release download URL. A network error, HTTP 5xx
or HTTP 429 is retried twice, after 1 s and 2 s; other HTTP errors are not
retried. If the download URL still fails, the file is fetched once more
through the GitHub REST API (the asset's API URL with
`Accept: application/octet-stream`, with the same retries), because GitHub's
download CDN can serve a cached error for one asset while the API serves it.
ytrack then prints `downloaded <file> through the GitHub API instead`. Both
paths accept only https (no redirect off https) and the same size limits, and
the signature and checksum checks run on the bytes either way.

### GitHub rate limits

`ytrack upgrade` and the daily release check read releases from GitHub's REST
API. Without a token it allows 60 requests an hour per IP address, shared by
every tool on the machine (and every machine behind the same NAT). ytrack
sends a token when it finds one, which raises the limit to 5,000 an hour:

1. `GH_TOKEN`, else `GITHUB_TOKEN`;
2. else the GitHub CLI's login (`gh auth token --hostname github.com`, given
   a second to answer, asked once per run). Only `ytrack upgrade` and the
   detached `upgrade --refresh` and `upgrade --auto` ask gh; the check a
   command runs alongside itself reads the two variables only, so it never
   starts a process;
3. else none.

Any token works, with no scopes: the releases are public. The token is sent
over https to `api.github.com` only: never to the release download hosts or
github.com, and a redirect to another host drops it. ytrack never prints or
logs it.

When the API still answers that its limit is spent (HTTP 403 or 429 with no
requests left, a `Retry-After`, or a secondary rate limit), ytrack falls back
to github.com itself: it reads the latest release's tag from where
`https://github.com/BrainerVirus/youtrack-cli/releases/latest` redirects
(without following it; a redirect off https, to another host or repository,
or to a tag that is not a release version is refused), or checks that the
release page of the tag `--version` names exists, and downloads the files from
`https://github.com/BrainerVirus/youtrack-cli/releases/download/<tag>/`. The
checks are the same: the signed checksums file, the archive's SHA-256 and the
`ytrack version` smoke test; a release without a signature is refused.

That page does not say when the release was published. The background
upgrade installs a release only once it is 24 hours old, so after a fallback
it uses the publication time an earlier check cached for that release, and
without one it waits for a later check that knows it. A manual
`ytrack upgrade` does not wait.

If both paths fail, `ytrack upgrade` says when the limit resets:

```text
GitHub's API is rate-limited until 14:32; set GH_TOKEN (or log in with gh) and retry
```

This project publishes no Homebrew, Scoop or WinGet package yet. If somebody
else's package put the binary in one of their directories, `ytrack upgrade`
prints that manager's command and changes nothing:

| Installed by | Detected path | Command |
| --- | --- | --- |
| Homebrew | `Cellar/`, `Caskroom/`, `/opt/homebrew/`, `/home/linuxbrew/.linuxbrew/` | `brew upgrade brainervirus/tap/ytrack` |
| Scoop | `scoop\apps\`, `scoop\shims\` | `scoop update ytrack` |
| WinGet | `Microsoft\WinGet\Packages\`, `Microsoft\WinGet\Links\` | `winget upgrade ytrack` |

A development build, which `make build` stamps with `git describe` output
when the commit is not a release tag (`0.8.0-3-gabc1234`, `0.8.0-dirty`), or a plain `cargo build` (`dev`), never
checks for releases and never
upgrades in the background. `ytrack upgrade` refuses to replace it with the
latest release; `ytrack upgrade --version v0.8.0` installs that release over
it when you mean to, and `--check` names the latest release.

### Background upgrade

ytrack upgrades itself: once a day it asks GitHub for the latest release (see
below), and when that release is newer and was published at least 24 hours
ago, a command starts `ytrack upgrade --auto` in the background and exits
without waiting for it. The child runs in its own session (on Windows, its own
process group without a console) with no standard input, so a program reading
ytrack's output, such as an agent, never waits on it. It makes the same
signature, checksum and `ytrack version` checks as `ytrack upgrade`, then runs
the new binary's `ytrack skill sync`, and writes its output to
`auto-upgrade.log` in the state directory.

The 24-hour wait lets a broken release be pulled before it reaches you; a
manual `ytrack upgrade` installs a new release at once. The background upgrade
does not start:

- when the release check does not run (see the list below);
- with `auto_upgrade: false` in `config.yml`, or `YTRACK_NO_AUTO_UPGRADE=1`
  (`check_update: false` turns it off too);
- when Homebrew, Scoop or WinGet installed ytrack, or its directory is not
  writable;
- while another upgrade holds the lock, or within an hour of the last start;
- after a failure, for 1 day, then 2, 4 and at most 8 days after each failure
  in a row; a successful upgrade, manual or not, resets it.

The result is recorded in `state.yml`. The next command run on a terminal
prints this once, or, after a failure, the new-release notice followed by
the error and when it retries:

```text
ytrack upgraded 0.6.2 → 0.7.0 in the background
```

### New-release notice

After a command run on a terminal, ytrack prints one line on stderr when a
newer release (not a prerelease) exists, for example:

```text
A new release of ytrack is available: 0.2.0 → 0.3.0; run `ytrack upgrade` (https://github.com/BrainerVirus/youtrack-cli/releases/tag/v0.3.0)
```

It keeps printing it, at most once every 24 hours per release, while the
installed binary is behind, also when the background upgrade is on, and adds
the last background upgrade failure if there is one. It prints nothing when
stderr is not a terminal or under `--json`.

The notice comes from the release cached in `state.yml` in the state
directory (`$XDG_STATE_HOME/ytrack`, else `%LOCALAPPDATA%\ytrack` on Windows,
else `~/.local/state/ytrack`), so printing it costs nothing. ytrack refreshes
that cache from GitHub at most once every 24 hours, in the background while
the command runs, with or without a terminal or `--json`, so agents that run
ytrack keep it current. A refresh still in flight a few milliseconds after
the command finishes is handed to a detached `ytrack upgrade --refresh`,
which caches the answer for the next run (its output goes to
`release-check.log` in the state directory), so a slow or unreachable server
never delays the exit. A failed or handed-off check also counts, so an
offline machine or a hanging server is asked once a day; the release cached
before it stays. The
check makes no request, and nothing is printed or upgraded:

- in CI (`CI`, `BUILD_NUMBER` or `RUN_ID` set);
- for `ytrack skill`, `ytrack upgrade`, `ytrack completion`, `ytrack doctor`
  and `ytrack feedback`;
- for development builds (a version that is not `X.Y.Z` or `X.Y.Z-rc.N`,
  such as `0.8.0-3-gabc1234` or `0.8.0-dirty`);
- with `YTRACK_NO_UPDATE_NOTIFIER=1`, or `check_update: false` in `config.yml`.
