---
name: ytrack
description: Load this first for any YouTrack task, before you open a file the user mentions - it says which files are needed and what stays out of a comment (hours and clock times). Read, search, create, edit and delete JetBrains YouTrack issues, comments, attachments, links and tags, apply YouTrack commands, log and report spent time (work items), and call the YouTrack REST API through the ytrack CLI, which is already logged in. Use for any YouTrack issue ID (APP-123), a youtrack.cloud or YouTrack Server URL, YouTrack queries, or YouTrack time tracking, instead of scraping the web UI or calling the API with curl.
metadata:
  version: "dev"
---

# ytrack

`ytrack` is a YouTrack CLI on your PATH: run the commands below yourself with
your shell tool. It is modelled on `gh`, but flags guessed from `gh` fail: when
this page does not show the flag or value you need (a count, a limit, a
filter), read `ytrack <command> --help` first.

Use it instead of the YouTrack web page or curl: it sends the stored token
itself. Leave a token file closed even when the user points to it: reading it
would copy the token into the conversation for nothing. What no command covers
goes through `ytrack api`.

## Hosts, auth and errors

- An issue URL selects its own host. When `--host` or `YTRACK_HOST` names
  another, ytrack exits 1 ("the issue URL is on X but --host is Y"): drop
  that one.
- Otherwise the active host answers: `ytrack auth status` says which one it is
  and why, and the global `--host` picks another. If an issue is not found,
  pass the `--host` the error names; [references/hosts.md](references/hosts.md)
  explains how a host is chosen.
- Exit codes: 0 ok, 1 failure, 2 cancelled, 4 not logged in or token
  rejected. On 1, stderr names the bad flag or value and often the command to
  run next. On 4, stop and give the user
  `ytrack auth login --host <host>`; another host or the web page would answer
  for the wrong place.
- `ytrack auth login` is for the user to run, not you, also when a fix names it:
  it needs their token, and `--insecure-storage` leaves that token in a plain
  file.
- A token that reaches the conversation or a command line is exposed for good:
  do not ask for one, pass one in a command or environment variable, or run
  `ytrack auth token`.
- A token or keyring error that exits 1 is not a missing login: run
  `ytrack doctor --json`, which finds the cause, and end your turn by telling
  the user what failed and the whole `fix` of each `warn` or `fail` check. A
  keyring that does not answer has to be unlocked first, since a plain login
  fails on it too. Do the same for any other error you cannot explain.
  `ytrack doctor --fix` changes files on their machine, so it needs their yes.
- A bug in ytrack itself: show the user
  `ytrack feedback --title '<what>' --command '<failing command>' --dry-run`.
  Sending it (`--yes`) opens a public GitHub issue, so wait for their yes.

## Read issues

```sh
ytrack issue view APP-123 --json summary,state,assignee,customFields,comments
ytrack issue view https://acme.youtrack.cloud/issue/APP-123 --comments 5   # latest 5 (no --limit)
ytrack issue comment list APP-123 --limit 5 --json id,author,created,text   # latest 5 as JSON, with their IDs
ytrack issue list -q 'project: APP Assignee: me #Unresolved'
ytrack issue list --project APP --assignee me --state 'In Progress' --sort 'updated desc'
ytrack issue list --project APP --all --limit 0 --json idReadable,summary,state
ytrack issue count 'project: APP #Unresolved'          # a number, no listing
ytrack issue activities APP-123 --category fields,comments --json timestamp,author,field,added
ytrack issue watchers APP-123 --json login
ytrack query list --json name,query                    # saved searches
```

- `--json <fields>` prints only those fields (`--help` lists them); ask for
  the ones you need. `--jq <expr>` filters it; spell `--jq` out, since in
  `issue list` `-q` is `--query`.
- `-q` takes YouTrack's search syntax:
  [references/queries.md](references/queries.md). Without `-q` or `--state`
  only unresolved issues are listed; `--all` adds resolved ones. `--limit`
  defaults to 30, `--limit 0` is all.
- Unsure of a field name or value in a query?
  `ytrack issue list -q 'State: ' --query-assist` prints YouTrack's
  completions instead of issues.
- `ytrack issue vote`, `unvote`, `watch` and `unwatch` act as the user, so run
  them only when asked to.

## Create and edit

```sh
ytrack issue create -p APP -s 'Crash on start' --description-file notes.md --field Type=Bug --assignee me --tag backend
cmd | ytrack issue create -p APP -s 'Title' --description-file -   # - reads stdin (also --body-file -)
ytrack issue edit APP-123 --field 'Priority=Critical' --field 'State=In Progress' --add-tag backend
ytrack issue edit APP-123 --field 'Type=Bug' --json customFields   # prints the issue as changed: no second command to check it
ytrack issue edit APP-123 --field 'Estimation=2d'     # period field: a duration such as 1w 2d 4h
ytrack issue edit APP-123 --assignee ''               # unassign
ytrack issue delete APP-123 --yes
```

- An issue has a `--summary` and a `--description`; a comment has a `--body`.
  Without a terminal, `issue create` needs `--project` and `--summary`.
  Never pass `--editor` (it waits for a human).
- `--field 'Name=Value'` sets a custom field by its project field name
  (`ytrack project fields APP` lists names, types, defaults and allowed
  values; names from a localized UI work too). A loose match is used with a
  `note:`; several matches are refused listing them: pick one, never guess.
  `A,B` is two values; write a comma inside a value as `\,`. `issue create`
  and `issue edit` read the issue back and exit 1 naming a field YouTrack did
  not change, so exit 0 means it is done; for a field they cannot set, use
  `issue command`.
- `--tag` (create) and `--add-tag`/`--remove-tag` (edit) take existing tags
  (`ytrack tag list`). When the tag the user named is missing, create it with
  `ytrack tag create <name>` and add it: naming it is the go-ahead, even if a
  similar tag exists.
- On a multi-value field `--field` replaces every value; to add or remove one,
  see [references/commands.md](references/commands.md).
- `issue delete`, `work-item delete` and `comment delete --permanent` cannot
  be undone: unless the user already asked for exactly that, confirm first.
  Without a terminal every delete needs `--yes`.

## Comment and attach

```sh
ytrack issue comment APP-123 --body 'Reproduced on 2026.2'   # no hours or clock times from notes
ytrack issue comment APP-123 --body-file reply.md     # long text
ytrack issue comment edit APP-123 4-17 --body 'Reproduced on 2026.3'
ytrack issue comment delete APP-123 4-17 --yes            # hidden, like the web UI
ytrack issue comment restore APP-123 4-17                 # brings it back
ytrack issue attach APP-123 dump.sql repro.sh
ytrack issue comment APP-123 --body 'See ![](shot.png)' --attach shot.png
ytrack issue attachments APP-123                          # files on the issue and its comments
ytrack issue download APP-123 -o out/
```

- Once a comment is posted, do not run the command again, even after a
  warning or exit 1: a rerun posts a duplicate that everyone is notified of.
  Correct it with `comment edit`.
- Upload and download files with these commands rather than `ytrack api`:
  [references/attachments.md](references/attachments.md).

## YouTrack commands

```sh
ytrack issue command APP-123 'State Fixed' --dry-run    # preview, changes nothing
ytrack issue command APP-123 'State Fi' --assist        # preview plus completions
ytrack issue command APP-123 APP-124 'State Fixed' --comment 'Fixed in 2026.3'
```

- Use a command for several issues at once or for what `issue edit` and
  `issue link` cannot do, and preview it first: it changes every issue you
  name. `✓ Applied` means YouTrack accepted it for all of them. More:
  [references/commands.md](references/commands.md).

## Links between issues

```sh
ytrack issue link --list-types                          # each type's two phrases
ytrack issue link APP-1 APP-2 --type 'depends on'       # APP-1 depends on APP-2
ytrack issue link APP-1 APP-5 APP-6 --type 'parent for'
ytrack issue link APP-1 --json phrase,issues           # its links
ytrack issue unlink APP-1 APP-2 --type 'depends on'
```

- Read "APP-1 <phrase> APP-2": `--type` is a phrase `--list-types` prints, and
  it sets the direction. A directed type's name (`Depend`) is refused.

## Time tracking (work items)

```sh
ytrack work-item add APP-123 --duration 1h30m --text 'Code review'
ytrack work-item add APP-123 --duration 45m --date 2026-10-06 --type Development
ytrack work-item add APP-123 --duration '1h 30m' --meeting      # meeting time
ytrack work-item list APP-123 --author me --since 2026-10-01 --json id,date,duration,text
ytrack work-item report --since 2026-10-01 --until 2026-10-31 --json minutes,issues,days   # across issues
ytrack work-item edit APP-123 115-3 --duration 2h
ytrack work-item delete APP-123 115-3 --yes
```

- `--duration` takes `1h30m`, `90m`, `1.5h` or bare minutes; days and weeks
  are refused. `--date` is today unless you pass `YYYY-MM-DD`.
- `--type` takes a work item type name (in the instance's language) or its ID
  (`117-0`); an unknown value lists each valid name with its ID.
- `edit` and `delete` take the work item ID from
  `ytrack work-item list APP-123 --json id`.

## REST API escape hatch

```sh
ytrack api /users/me --fields login,fullName
ytrack api /issues -X GET -f query='project: APP #Unresolved' --fields idReadable,summary --paginate
```

YouTrack returns only the attributes named in `--fields`. Any `-f`, `-F` or
`--input` makes the request a POST, and a POST to `/issues` creates an issue,
so a read with parameters needs `-X GET`. More:
[references/api.md](references/api.md).

## Where gh habits fail

- `gh issue list --search` → `ytrack issue list -q '<YouTrack query>'`
- `gh issue list --repo` → `ytrack issue list --project APP`
- `gh issue create --title --body` → `ytrack issue create --summary --description`
- `gh issue close` → `ytrack issue edit APP-123 --field State=Fixed`
- `gh issue edit --add-label` → `ytrack issue edit APP-123 --add-tag <name>`
- `gh auth status --hostname` → `ytrack auth status --host <host>`
- `--state` takes a State value, not `open` or `closed`: use `#Unresolved` or `--all`.

## Before you post a comment

Check its text, also when it was drafted before this page was read. A comment
never says how long the work took, because time is tracked in work items: the
note `- 09:30-10:45 (1h15m): fixed the login` becomes `- Fixed the login`, and a
`Total: 2h` line goes, unless the user asks to show them.

Hours in notes are not a request to log them: log nothing, and tell the user you
left them out. When they do ask to log the time, it goes in
`ytrack work-item add`, a second call: its `--text` is one line about the work
and never replaces the comment.
