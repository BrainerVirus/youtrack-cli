# What ytrack is and why

The product decisions behind `ytrack`, an unofficial command-line interface for
JetBrains YouTrack. It should feel familiar to people who use `gh` and `glab`,
while keeping YouTrack's own concepts, query language and commands.

How to use each command is in the [README](../README.md) and the other pages
of this folder; how the Rust build came about is in
[rust-port.md](design/rust-port.md). This page holds what those do not: what
was decided, why, and how YouTrack behaves where its documentation is silent.

## Decisions

1. **Build, don't adopt.** Existing YouTrack CLIs are small, unbacked projects.
   This one aims for `gh`/`glab` parity and a JSON contract that
   [Workit](https://github.com/BrainerVirus/workit) can rely on. The
   agent-frugal output idea comes from [DorskFR/yt](https://github.com/DorskFR/yt).
2. **One static binary per platform, in Rust since 2026-12.** No runtime to
   install and a fast start. ytrack began in Go, because the patterns of `gh`
   and `glab` (both Go, MIT) transfer. The Rust version keeps every command,
   flag, output and exit code and is smaller and faster.
3. **Executable name `ytrack`.** `yt` collides with three existing tools. The
   repository stays `youtrack-cli`. Environment variables use the `YTRACK_`
   prefix.
4. **Requests are written by hand.** YouTrack publishes an OpenAPI description,
   but no client is generated from it: custom fields and activities are
   polymorphic (`$type`), no generator was shown to handle that well, and ytrack
   uses a small part of the API. That part is listed in
   `api/contract/youtrack-contract.json`. Tests check ytrack's requests
   against the list and a weekly job checks the list against live servers, so a
   change on JetBrains' side shows up before a user meets it
   ([CONTRIBUTING.md](../CONTRIBUTING.md#the-rest-contract)). ytrack never
   downloads the description when it runs.
5. **Agent output.** `--json <field,...>` takes an explicit field list (the `gh`
   rule), so output is frugal by default. `--json` with no fields lists the
   available ones. Field names are ytrack's own, documented per command, not
   YouTrack's wire names, so a change of the API does not break scripts. Also:
   `--jq`, `--template`, errors on stderr, and pipe-safe output with no color or
   prompts when not on a terminal. Exit codes follow `gh`: 0 success, 1 failure
   (including usage errors), 2 cancelled, 4 authentication required.
6. **Login.** `ytrack auth login` is an assisted permanent-token login:
   - it opens `<host>/users/me?tab=account-security` and tells the user to
     create a token named `ytrack` with scope `YouTrack`;
   - it reads the token from a hidden prompt or from stdin (`--with-token`);
   - it verifies the token with `/api/users/me` before saving it.

   On Server with an external Hub the token page lives in Hub. If the
   instance page is missing, `auth login` prints the docs link.

   There is no browser login: `--web` is reserved and refused. YouTrack has no
   device-code flow and no client registration that an outside program can count
   on, so an administrator of each instance would have to register an OAuth
   client first (in YouTrack from 2026.2, in Hub before that). A permanent token
   needs nobody else.

7. **Credentials and precedence.** The OS keyring holds one entry per host.
   Login fails when no keyring is available unless `--insecure-storage` is
   passed (file written `0600`): a token never ends up in plain text without the user asking for it.
   Tokens never appear in argv, and `--debug` redacts `Authorization`.
   `auth status` masks the token; `auth token` prints it on request. The full
   rules are in [auth.md](auth.md#which-host-a-command-uses).
   - **The host follows the folder.** People work on several instances at once,
     so a host can be tied to folders (`ytrack auth paths`). What the user names
     (`--host`, an issue URL, `YTRACK_HOST`) comes before the folder, and the
     default host comes last. Globs ignore case on macOS and Windows; the system
     decides that, the file system is not probed.
   - **An issue key can correct the host.** When the folder or the default picked
     a host without the key's project and exactly one other logged-in host has
     it, the command uses that one and says so. A read looks this up only after
     a 404, to cost nothing in the usual case. A write looks it up first, so that
     it never reaches a host that does not own the key.
   - **A host tied to other folders is private.** It is never contacted, used or
     named from outside them, not even in an error message.
   - Token precedence: `YTRACK_TOKEN` (a runtime override for CI that is never
     saved by `auth login`), then the keyring entry for the host.
   - Config is YAML in the user config dir: `config.yml`, `hosts.yml`, which
     has no secrets, and `credentials.yml` for `--insecure-storage`.
8. **Workit calls `ytrack ... --json`** when it is installed, so field names and
   exit codes are a contract with another program, not only with people.
9. **Supported servers: YouTrack Cloud, and Server 2025.1 or later.** Only Cloud
   is tested: Server has no public instance for the weekly contract check, and
   the [integration suite](integration-tests.md) runs on a Cloud one. ytrack
   uses `/api/users/me` and avoids the Hub user endpoints that
   [moved in 2026.1](https://www.jetbrains.com/help/youtrack/devportal/hub-rest-api-deprecated-endpoints-2026-1.html).
10. **Commands are workflows, not endpoints.** `ytrack api` reaches the whole
    REST API, custom endpoints of YouTrack apps included, and accepts both
    `/issues` and `/api/issues`. A command of its own is for something people do
    often and that ytrack can make simpler or safer. Projects, agile boards,
    articles, users and administration stay with `ytrack api` until there is
    such a need. What belongs to another system is not planned: Git
    repositories and branches, pull requests, pipelines.

11. **Instance language (2026-12).** ytrack works the same on an instance in
    any language, and nothing it sends depends on one. The REST API returns
    canonical `name`s; ytrack sends and reads those, and writes through REST
    attributes instead of command words (`voters.hasVote`,
    `watchers.hasStar`, custom fields). The compatibility layer translates
    only at the edge, for text a user or agent types: the keywords YouTrack
    translates (`for` in searches and commands, `in` in commands) are sent as
    the fields they stand for (`Assignee`, `Project`), and the `localizedName`
    of fields, enum and state values and link types is accepted as an alias
    of the canonical name. Every rewrite or alias prints a `note:` line; an
    alias that collides with another canonical name is refused, never
    guessed. Output is canonical too: where the API has a text only in the
    instance's language, ytrack derives the English one from what does not
    change, the ISO 8601 id of a period and the id, custom field or link type
    behind an activity's field. Names chosen on the instance and YouTrack's
    answers to typed commands and queries stay as they are.
    ytrack never parses YouTrack's message text (it follows the
    user's profile language); errors are classified by HTTP status and the
    `error` code. Details: [issues.md, Keywords and
    languages](issues.md#keywords-and-languages).

## Principles

- **YouTrack's own languages come first.** `issue list -q` takes YouTrack's
  query syntax and `issue command` its command language. Flags such as
  `--project` and `--assignee` only add terms to the query. The one thing
  ytrack rewrites is the translated keywords of decision 11.
- **Never guess between two.** A field, value, host or link type that matches
  more than one thing is refused with the candidates named, because a wrong
  write is worse than an error.
- **Ask for what is needed.** YouTrack returns only the attributes named in
  `fields=`, so each command requests what it prints and no more.
- **Read back what YouTrack may ignore.** It can answer 200 and change nothing,
  so creating and editing issues, votes, stars and comment files are checked
  after the write, and the command fails when the change is not there.
- **Writes are sent once.** Reads are retried; a lost answer to a write must
  not create a second comment or work item.
- **What cannot be undone is confirmed**, on a terminal by asking and elsewhere
  by requiring `--yes`.

## How YouTrack behaves

Found by trying it on YouTrack Cloud, and not in JetBrains' documentation.

### Files on a comment

`issue comment --attach` first posts the text (`POST /issues/{id}/comments`),
then uploads the files in one multipart request to
`POST /issues/{id}/comments/{commentId}/attachments`. The OpenAPI description
does not list that endpoint, but YouTrack Cloud serves it
([#44](https://github.com/BrainerVirus/youtrack-cli/issues/44)). It answers 200
to every other way that was tried, and ignores the files:
`IssueComment.attachments` with `base64Content` in the create or update body
([#31](https://github.com/BrainerVirus/youtrack-cli/issues/31)), and the IDs of
files uploaded to the issue, sent in a comment update.

A file that YouTrack kept nowhere is uploaded to the issue instead
(`POST /issues/{id}/attachments`), where YouTrack still finds it for the
comment's `![](name)`. The command then reads
`attachments(id,name),textPreview` of the comment and gives each file a state:

- `comment`: on the comment.
- `issue`: on the issue only, and the comment shows it (its `textPreview` holds
  the file's `/api/files/<id>` address or `data-attachment-id`) or does not name
  it. The command warns and exits 0.
- `failed`: neither on the comment nor shown by it. The command exits 1 with the
  comment's URL and those names.

Every message after the post says not to run the command again, since the
comment and the uploads exist.

### Attachments

`GET /issues/{id}/attachments` lists the files of comments too; `comment` is
null for a file on the issue. Each has a signed `url`, a path from the server
root (`[service path]/api/files/{id}?sign=…&updated=…`) that is not in the
OpenAPI description. `issue download` fetches it with the same client and the
same token rules as any request.

### Links

A link reads "APP-1 *phrase* APP-2", and the phrase picks the collection of the
issue it is added to: a link type's `sourceToTarget` phrase is `<typeId>s`
(OUTWARD), its `targetToSource` phrase `<typeId>t` (INWARD), and an undirected
type is `<typeId>` (BOTH). A directed type's name does not say which way the
link goes, so `--type` refuses it. The phrases are the type's own and do not
change with the UI language; the translated ones come in separate
`localized…` attributes.

Adding a link that exists changes nothing. To remove one, YouTrack needs the
target's database ID: with a readable ID it answers 404. So `issue unlink`
first reads the linked issues, and removes nothing when a target is not among
them.

## Name and attribution

ytrack calls itself unofficial wherever it introduces itself, and avoids
branding that suggests JetBrains made or endorses it. Code adapted from other
projects keeps their notices ([NOTICE](../NOTICE)).

## YouTrack references

- [REST API](https://www.jetbrains.com/help/youtrack/devportal/youtrack-rest-api.html)
  and its [resources](https://www.jetbrains.com/help/youtrack/devportal/api-resources.html)
- [OpenAPI description](https://www.jetbrains.com/help/youtrack/devportal/youtrack-openapi-specification.html),
  served by every instance at `<service URL>/api/openapi.json`
- [`fields` syntax](https://www.jetbrains.com/help/youtrack/devportal/api-fields-syntax.html),
  [query syntax](https://www.jetbrains.com/help/youtrack/devportal/api-query-syntax.html)
  and [pagination](https://www.jetbrains.com/help/youtrack/devportal/api-concept-pagination.html)
- [Commands](https://www.jetbrains.com/help/youtrack/devportal/resource-api-commands.html)
- [Users: YouTrack or Hub](https://www.jetbrains.com/help/youtrack/devportal/api-users-yt-vs-hub.html)
- [OAuth](https://www.jetbrains.com/help/youtrack/devportal/OAuth-authorization-in-youtrack.html)
