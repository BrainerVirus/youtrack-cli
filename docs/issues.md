# Issues

Every command takes an issue as its ID (`APP-123`) or its web URL. A URL may
be `/issue/APP-123`, with or without the title slug, or
`/projects/APP/issues/APP-123`; it selects its host (see
[auth.md](auth.md#which-host-a-command-uses)). A URL pasted without its
scheme (`acme.youtrack.cloud/issue/APP-123`) is read as https, or as the
logged-in host's own scheme.

## List and view

```sh
ytrack issue list -q 'project: APP Assignee: me #Unresolved'   # YouTrack's own query syntax
ytrack issue list --project APP --assignee me --state Open --sort 'updated desc'
ytrack issue list --project APP --all --limit 0                  # resolved too, every match
ytrack issue list -q '#Unresolved' --json idReadable,summary,state,url
ytrack issue view APP-123 --comments                             # with the latest 10 comments
ytrack issue view APP-123 --comments 25                          # the latest 25 (0 for none)
ytrack issue view https://acme.youtrack.cloud/issue/APP-123 --web
```

On a terminal, `issue list` prints a table; through a pipe, tab-separated
lines with RFC 3339 times:

```text
ID       SUMMARY                STATE        PRIORITY  ASSIGNEE  UPDATED
APP-124  Login fails on Safari  In Progress  Critical  jdoe      about 2 hours ago
APP-118  Export to CSV          Open         Normal              about 3 days ago
```

- `-q`/`--query` is sent as written, except that the keyword `for:` is sent
  as `Assignee:` (see [Keywords and languages](#keywords-and-languages)).
  `--project`, `--assignee`, `--state` and `--sort` add `project: APP`,
  `Assignee: <login>`, `State: {In Progress}` and `sort by: updated desc`.
  `--assignee me` sends your own login; when YouTrack rejects the search,
  the error asks whether the `--assignee` value is a login.
- Without `--query` or `--state`, only unresolved issues are listed
  (`#Unresolved` is added); `--all` includes resolved ones.
- `--limit` defaults to 30; `--limit 0` lists every match.
- In `issue list`, `-q` is `--query`; spell out `--jq` for jq. With
  `--json`, a `-q` that looks like a jq expression is refused with that hint.
- `--json` with no fields lists the available ones. Only the attributes the
  table or the requested fields need are fetched.
- `--query-assist` lists no issues: it prints YouTrack's completions for the
  end of `--query`, each as the full query it makes and a description
  (`ytrack issue list -q 'State: ' --query-assist`). End the query with a
  space to ask what may follow it. With `--json` (fields `query`, `option`,
  `description`, `completionStart`, `completionEnd`) or `--jq`, it prints
  the completions as JSON instead. When YouTrack cannot parse a query,
  `issue list` and `issue count` end the error with this command for it.

## Count, history, watchers and votes

```sh
ytrack issue count 'project: APP #Unresolved'           # a number
ytrack issue count 'Assignee: me' --json query,count
ytrack issue activities APP-123                         # every change, oldest first
ytrack issue activities APP-123 --category fields,comments --json timestamp,author,field,removed,added
ytrack issue watchers APP-123 --json login,starred
ytrack issue vote APP-123                               # prints APP-123<TAB><votes>
ytrack issue unvote APP-123
ytrack issue watch APP-123                              # star it: prints APP-123<TAB>watching
ytrack issue unwatch APP-123 --json watching
ytrack query list                                       # saved searches: id, name, owner, query
```

- `issue count` sends the query as `issue list -q` does, `for:` as
  `Assignee:` (none counts every issue you can see). YouTrack answers -1 while it is still counting; ytrack asks again,
  waiting a little longer each time, for up to a minute.
- `issue activities` (alias `history`) shows when, who, the kind of change,
  the field, and the values removed and added (entities by name, login or
  issue ID). `--category` keeps one kind, repeatable or comma-separated:
  `created`, `resolved`, `summary`, `description`, `fields`, `comments`,
  `attachments`, `links`, `tags`, `work`, `project`, `visibility`, `votes`,
  or a YouTrack category ID such as `CustomFieldCategory`. `--limit` caps the
  number of changes. `--json` fields: `id`, `timestamp`, `author`,
  `category`, `field`, `added`, `removed`. The field has the same name in
  every language: a custom field's own name (`State`), YouTrack's English
  word (`summary`, `tag`, `resolved date`, `work`) or, for a link, the link
  type's own phrase (`Depends on`).
- `issue watchers` lists who gets the issue's notifications; `starred` is
  true for those who starred it (the others watch through a tag or a saved
  search).
- `issue vote` and `issue unvote` cast and remove your vote through the REST
  API (the issue's `voters.hasVote`) and print the new vote count; YouTrack
  does not let you vote for an issue you reported, and ytrack says so when
  you are its reporter. `--json` fields: `issue`, `url`, `votes`, `voted`.
- `issue watch` and `issue unwatch` star and unstar the issue through the
  REST API (the issue's `watchers.hasStar`), so they work whatever the
  instance's language. Unstarring does not stop notifications that come
  through a tag or a saved search. `--json` fields: `issue`, `url`,
  `watching`.
- None of the four uses a command word, so they work whatever the
  instance's language. All four read the issue back: when the vote or star
  is not what was asked, they exit 1 instead of reporting success.
- `query list` lists the saved searches you can see; pass a `query` to
  `issue list -q` or `issue count`. `--json` fields: `id`, `name`, `query`,
  `owner`.

## Create and edit

```sh
ytrack issue create --project APP --summary 'Login fails on Safari'
ytrack issue create -p APP -s 'Crash on start' --field Priority=Critical --field Type=Bug --assignee me
ytrack issue create -p APP -s 'Spike' --description-file notes.md --tag backend --json idReadable,url
ytrack issue edit APP-123 --summary 'Login fails on Safari 18' --field 'Priority=Critical'
ytrack issue edit APP-123 --field 'Fix versions=2026.3,2026.4' --add-tag backend --remove-tag triage
ytrack issue edit APP-123 --field 'Estimation=2d'
ytrack issue edit APP-123 --assignee ''      # unassign
```

`issue create` asks for a missing project or summary on a terminal;
otherwise `--project` and `--summary` are required. The description comes
from `--description`, `--description-file` (`-` for standard input) or
`--editor`.

What you write in the editor, for a description or a comment, is not lost
when it cannot be sent: after an error, Ctrl-C or an editor that fails,
ytrack says in which file the text is. Send it from there with
`--description-file` or `--body-file`. Once the text is sent the file is
removed.

`--field 'Name=Value'` (repeatable) sets a custom field by its project field
name. The value is checked against the project's field definitions, which
`ytrack project fields APP` lists (see [Tags and project fields](#tags-and-project-fields)):

| Field kind | Value |
| --- | --- |
| enum, state, version, build, owned, group | an element name (case is ignored) |
| user | a login, an e-mail address, a full name or `me` |
| date | `YYYY-MM-DD` |
| date-time | `2026-10-07T14:30` (local time) or RFC 3339 |
| number | a number |
| text, string | any text |
| period, such as Estimation | a duration such as `1w 2d 4h`, set with a YouTrack command so the work schedule applies |

A multi-value field takes a comma-separated list, which replaces its values;
to add or remove one value, use `issue command` with `add` or `remove`.
Commas in such a list follow these rules:

- For element names and groups, a comma with no space after it always
  separates two values. A comma followed by a space separates them too,
  unless the pieces around it together name one of the field's values: then
  they stay one value. So with the values `A`, `B` and `A, B`, `A,B` sets
  `A` and `B` and `A, B` sets `A, B`;
  `--field 'Iteration=Nov 16 – 29, 2026,Nov 30 – Dec 13, 2026'` sets two
  sprints.
- For users, any comma can be part of a full name or e-mail: `Doe, Zed`
  and `Doe,Zed` both name the user called *Doe, Zed*. When each piece is
  also a login (`doe` and `zed`), nothing is sent: write the logins exactly
  as they are, without spaces (`doe,zed`), for those two users, or
  `Doe\, Zed` for the one.
- `\,` is always a comma inside a value. Use it for a value whose own
  comma has no space after it (`C\,D`), and where ytrack cannot read the
  field's values: `--field 'Iteration=Nov 30 – Dec 13\, 2026'`.

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="img/field-dark.svg"><img src="img/field.svg" alt="--field Sprint=Nov 30 – Dec 13 matches no value exactly or ignoring case, and loosely matches only Nov 30 – Dec 13, 2026, which ytrack writes with a note; several matches or a near miss are refused" width="720"></picture></p>

Names and values are matched in steps, and the first step with a match
decides: exactly, then ignoring case, then loosely. Loosely means, for a
field name, ignoring separators and a plural ending (`Assignee` for the
field `Assignees`, `due_date` for `Due Date`); for a value, ignoring dash
variants, repeated spaces and a space before a comma
(`Nov 30 - Dec 13 , 2026`; a comma without a space after it never matches
one with a space, so `Q3,2026` is not `Q3, 2026`), then a prefix that ends at a word boundary: the
value must go on with a space, a dash with a space on each side
(` – `, ` - `, ` — `) or a comma and a space, and then a letter or a digit
(`Nov 30 – Dec 13` for `Nov 30 – Dec 13, 2026`, `Sprint 1` for
`Sprint 1, 2026`, `In` for `In Progress`). A typed value that reads as a
version (digits and dots, optionally after a `v`: `2.1`, `v1`) only takes the
comma (`3.0` for `3.0, 2026`), since `2.1 – 2.2` and `v1 beta` are other
versions. Anything else is no boundary: a dot, a slash, a bracket, a dash or
comma right after the text, or a separator followed by a symbol. So `Nov 1` is
never `Nov 16 – 29, 2026`, `2.1` never `2.1.5`, `2.1 – 2.2` or `2.1—2.2`, `v1`
never `v1-rc`, `Release 1` never `Release 1/hotfix` or `Release 1-/hotfix`, and
`Fixed` never `Fixed (QA)`, `Fixed-(QA)` or `Fixed,(QA)`: those are only
suggested.
For a user, loosely means an e-mail address, then a
full name. A loose match is used only when it is the only one, and a line on
stderr says so (`note: using field "Assignees" for "Assignee"`); `--json`
output is unchanged. When a step matches more than one, nothing is sent and
the error lists them (`did you mean "akim" or "akim2"?`), each once and as
YouTrack spells it (`"Done" or "done"` when two differ only by case): ytrack
never guesses between two. Archived values count too: one is refused as archived,
commas and all, and a value that loosely matches an active and an archived
one is refused naming both. A name or value that is only close (a misspelling, a
partial word such as `Crit`) is suggested, never written. Two `--field`
names that resolve to one field are refused.
The name the UI shows in the instance's language counts in the first two
steps, for fields and for enum and state values (`--field 'Estado=En curso'`
on a Spanish instance writes `State` `In Progress`), with a `note:` line;
ytrack always sends the canonical name. A name that is one field's (or
value's) localized name and another's own name is refused naming both.
`Name=` clears a field unless the project requires one. A version, build,
enum or owned field whose value set is still empty is refused before
anything is sent, naming the field. Without access to the project settings,
the definitions come from the issue (edit) or from an issue in the project
(create). `issue edit` sends only what you pass. Both read the issue back and
exit 1 naming any field YouTrack did not change, a period field set by
command included (`issue create` first prints the new issue's ID and URL).
A period is compared by its minutes under the instance's work schedule
(minutes a day, days a week). Reading that schedule can need the
administrator role; without it, a period that the read-back leaves open (a
duration in weeks read back in days) counts as set.

`--tag` (create) and `--add-tag`/`--remove-tag` (edit) take existing tag
names; an unknown one is refused, naming `ytrack tag create <name>`.

## Tags and project fields

```sh
ytrack tag list                                   # id, name, owner
ytrack tag list --json name --jq '.[].name'
ytrack tag create 'needs review'                  # then --tag 'needs review' works
ytrack project fields APP                         # name, type, required, default, values
ytrack project fields APP --json name,type,bundle,required,default
```

`tag create` creates a tag you own and prints its name. A tag you can already
see with that name, ignoring case, is not created again: it exits 1 naming
it. JSON fields: `id`, `name`, `owner` (a login, or null).

`project fields` lists what `--field` takes: each custom field's `name`, its
YouTrack `type` (`enum[1]`, `user[1]`, `version[*]`, `period`, `date`, ...;
`[*]` takes several values), whether it is `required`, its `default` (value
names, user logins) and its `bundle`, the values it accepts (a group field's
groups; empty for user fields). `<project>` is a short name or a project
name. Without permission to read the project settings, the fields come from
one of the project's issues and `default` is null; a line on stderr says so.
An unknown `--field` name lists the project's fields and points at this
command.

## Delete

```sh
ytrack issue delete APP-123          # asks first on a terminal
ytrack issue delete APP-123 --yes    # required without a terminal
```

`issue delete` deletes the issue with its comments, attachments and work
items; YouTrack cannot undo it. On a terminal it shows the issue's ID and
summary and asks; answering no exits 2. Without a terminal it refuses, and
sends nothing, unless `--yes` is given.

## Comments

```sh
ytrack issue comment APP-123 --body 'Reproduced on 2026.2'
git log -1 --format=%B | ytrack issue comment APP-123 --body-file -
ytrack issue comment APP-123 --body 'Fixed: ![](after.png)' --attach after.png --attach report.html
ytrack issue comment list APP-123                          # id, author, created, text
ytrack issue comment list APP-123 --limit 0 --json id,author,text,url
ytrack issue comment edit APP-123 4-17 --body 'Reproduced on 2026.3'
ytrack issue comment delete APP-123 4-17 --yes           # hidden, restorable
ytrack issue comment restore APP-123 4-17
ytrack issue comment delete APP-123 4-17 --permanent --yes
```

`issue comment <id>` adds a comment; `issue comment add <id>` is the same.

With no `--body`, `--body-file` or `--editor`, the editor opens on a
terminal. The editor is `$YTRACK_EDITOR`, `$GIT_EDITOR`, `$VISUAL` or
`$EDITOR`.

`--attach` (repeatable) posts the comment, then uploads the files to it. The
text shows a file inline when it names it, as `![](after.png)` or
`[report](report.html)` (a path you gave, such as `shots/after.png`, is
rewritten to the name); the others are listed under the comment. If a file
ends up on the issue instead, the command warns and exits 0 (the comment
still shows a file it names); it exits 1 naming each file that is neither on
the comment nor shown by it. After either, do not run it again, since the
comment and the uploads exist: check with `issue attachments` and add a
missing file with `issue attach`. `--json attachments` reports each file's
`state`: `comment`, `issue` or `failed`. A missing file stops the command
before anything is posted.

`issue comment list` lists the latest `--limit` comments (30 by default, `0`
for all), oldest first, one line each; deleted comments are left out.
`--json` reports `id`, `text`, `author`, `created`, `updated` (null when never
edited), `url` and `attachments`.

`issue comment edit <id> <comment-id>` replaces a comment's text from
`--body`, `--body-file` or `--editor` (which opens on the current text; it is
the default on a terminal) and prints the comment's URL. An empty text is
refused and an unchanged one sends nothing. `--json` reports `id`, `text`,
`author`, `created`, `updated` and `url`.

`issue comment delete <id> <comment-id>` deletes a comment the way the web
UI does: it hides it from the issue (`POST` `{"deleted": true}`), and
`issue comment restore <id> <comment-id>` brings it back. Both need the Delete
Comment permission for your own comments and Delete Not Own Comment for
others'. `--permanent` removes the comment and its files from YouTrack
instead, which cannot be undone and needs the right to delete comments
permanently. A 403 names the permission that is missing. On a terminal
`delete` shows the comment and asks; without one it needs `--yes`. `--json`
reports `id`, `issue`, `deleted` and `permanent`.

## Attachments

```sh
ytrack issue attach APP-123 dump.sql repro.sh     # prints name<TAB>id per file
ytrack issue attachments APP-123                  # name, id, size, type, created, author, comment
ytrack issue download APP-123 -o out/             # prints name<TAB>bytes per file
ytrack issue download APP-123 trace.log 8-123 --clobber
ytrack issue download APP-123 --comment 4-17
```

`issue attach` attaches files to the issue itself in one request, streaming
each regular file from disk, so a large file is not held in memory; a file
that changes size during the upload fails it. A pipe such as `<(cmd)` is read
into memory first. A missing file, a directory or a device stops it before
anything is sent.

`issue view --json comments` gives each comment an `attachments` list
(`[{name, id, size, mimeType}]`, empty when it has none).

`issue attachments` lists the files on the issue and on its comments
(`--json name,id,size,mimeType,created,author,commentId`). `issue download`
saves all of them, or those named by name or attachment ID, or with
`--comment <id>` the files of one comment, into `-o`/`--dir` (created when
missing; the current folder by default), using the same host as `issue view`.
It never overwrites a file unless `--clobber` is given, saves a name holding
a path such as `../x` as `.._x`, saves a name Windows cannot hold under a safe
one (`NUL.txt` as `_NUL.txt`, `a. ` as `a__`, `a?b` as `a_b`), adds the
attachment ID to a name used twice (and says so on stderr), and exits 1
naming any file that failed while the others still download. Ctrl-C removes
the partly written file and exits 2. A file URL outside the service URL's
origin, or one holding a user name or password, is refused, and so is a
redirect to another host or from https to http.

## YouTrack commands

```sh
ytrack issue command APP-123 'State In Progress'
ytrack issue command APP-123 APP-124 APP-130 'Assignee me' --dry-run   # preview only
ytrack issue command APP-123 'State Fixed' --comment 'Fixed in 2026.3' --silent
ytrack issue command APP-123 APP-124 'tag regression' --json issues,commands
```

`issue command` takes YouTrack's own [command
language](https://www.jetbrains.com/help/youtrack/cloud/commands.html). The
last argument is the command and every argument before it is an issue; all of
them change in one request. Issue URLs in one call must share a host.

- `--dry-run` asks YouTrack how it parses the command and changes nothing; it
  exits 1 when a part is not understood.
- `--assist` does the same and also prints YouTrack's completions for the
  end of the command, each as the full command it makes, marked `>`
  (`ytrack issue command APP-123 'State Fi' --assist`); with `--json` they
  are in `suggestions`.
- `--comment` adds a comment with the change; `--silent` skips notifications
  and needs the *Apply Commands Silently* permission. Without it YouTrack
  answers 403 and changes nothing; the error prints the same command without
  `--silent` to run (watchers are then notified), or ask a project admin for
  the permission.
- When YouTrack rejects the command (HTTP 400), the error says nothing was
  changed and prints the `--dry-run` line that shows how each part parses.
  When the command starts with a near miss of one of the issue's fields
  (`Assignee me` where the field is `Assignees`), the error, and a failing
  `--dry-run`, also name the field and the
  `ytrack issue edit APP-123 --field 'Assignees=<value>'` that sets it
  through the REST API, which needs no command words in any language.
- YouTrack translates the keywords `for` and `in` into the instance's
  language. When it rejects a command with them, ytrack asks it to parse
  the command again with `for <user>` as `Assignee <user>` and
  `in <project>` as `Project <project>`; when every part then parses, ytrack
  applies (or previews) that and prints a `note:` line, and `--json`
  `command` is the command sent. A command YouTrack understood as written
  is never changed. See [Keywords and languages](#keywords-and-languages).
- `--json` reports `issue`, `url`, `issues` (every issue with its URL),
  `command`, `dryRun`, `commands` (the parsed parts) and `suggestions`
  (`{option, description, command}`, with `--assist`).

## Links

```sh
ytrack issue link --list-types                        # name and both phrases of each link type
ytrack issue link APP-1 APP-2 --type 'depends on'     # APP-1 depends on APP-2
ytrack issue link APP-1 APP-5 APP-6 --type 'parent for'
ytrack issue link APP-1 APP-9 --type relates
ytrack issue link APP-1                               # its links of every type: phrase<TAB>issue
ytrack issue link APP-1 --json phrase,direction,issues  # the same as --list
ytrack issue unlink APP-1 APP-2 --type 'depends on'
```

```text
$ ytrack issue link --list-types
NAME       OUTWARD           INWARD      DIRECTED
Relates    relates to                    false
Depend     is required for   depends on  true
Duplicate  is duplicated by  duplicates  true
Subtask    parent for        subtask of  true
```

A link reads "APP-1 *phrase* APP-2". `--type` takes a link type's phrase as
the instance defines it (`depends on`, `is required for`, `subtask of`,
`relates to`, ...; case is ignored), and the phrase picks the direction:
"A depends on B" and "B is required for A" are the same link. An undirected
type also answers to its name (`--type Relates`); a directed type's name
(`Depend`) says no direction and is refused with the valid phrases. These
phrases are the same in every UI language. The phrase or type name the UI
shows in the instance's language (`--type 'depende de'` on a Spanish
instance) is accepted too: ytrack links with the type's own phrase and
prints a `note:` line; a phrase that is one type's localized phrase and
another's own is refused naming both.

Linking issues that are already linked that way changes nothing. A target
issue that does not exist is named (`issue APP-999 not found on <host>`).
`issue unlink` refuses, and removes nothing, when a target is not linked that
way.

`--json` reports `issue`, `type`, `phrase`, `direction` (`OUTWARD`, `INWARD`
or `BOTH`) and `issues`; `--list-types --json` reports `id`, `name`,
`sourceToTarget`, `targetToSource` and `directed`.

## Keywords and languages

YouTrack's REST API returns the canonical (English) names of built-in
fields, values and link types, whatever the UI language, and ytrack sends
and reads those. The search and command languages are more tolerant: on a
Spanish instance, `State: {In Progress}`, `Priority: Critical`,
`#Unresolved`, `created: Today`, `sort by:` and the commands `State Fixed`,
`Assignee me`, `tag x`, `vote` and `depends on APP-2` all work in English.
What decides is the instance's language (its global settings), not your
profile's.

Two English keywords are translated and not understood elsewhere: `for`
(search and command) and `in` (command). On a Spanish instance `for: me`
silently matches nothing, and `for me` is an unknown command. ytrack
writes them as the fields they stand for, which work in every language:

| Typed | Sent | Where | When |
| --- | --- | --- | --- |
| `for: <user>` | `Assignee: <user>` | `issue list -q`, `issue count` | always (YouTrack treats them the same) |
| `for <user>` | `Assignee <user>` | `issue command` | only after YouTrack rejected the command and parses the rewrite |
| `in <project>` | `Project <project>` | `issue command` | the same |

The value is kept as typed, `me` included (YouTrack accepts `me` in every
language). Only a keyword in term position changes, never text inside
braces or double quotes (`State: {for sale}`, `"for me"`), and each rewrite
prints a `note:` line on stderr. YouTrack negates a value, not a keyword:
`for: -me` is sent as `Assignee: -me`; `-for: me` is not a valid query in
any language (nor is `-Assignee: me`) and is sent as typed.

`issue command` tries the smallest rewrite first: every `for` alone, then
every `in` alone, then both (with up to four of them, each one alone
before any two). It previews each and applies, once, the first one YouTrack
understands in every part, so in `State In Progress for me` the `In` of the
value stays and `State In Progress Assignee me` is applied. When none is
understood, nothing is applied and the error is YouTrack's answer to the
command as written. The `--comment` text is never rewritten; the command
word `comment` is a command like any other (`comment for me` is applied as
`comment Assignee me`). `issue list --query-assist` and
`ytrack api` send the text as written.

Names the UI shows in the instance's language (`Estado`, `En curso`,
`depende de`) are accepted as aliases by `--field` and `issue link --type`,
as described above.

What ytrack prints does not follow the language either. YouTrack translates
the units of a period (`1s 2d` for one week and two days in Spanish); ytrack
always shows `1w 2d`, which `--field` takes back. Three kinds of text are
printed as YouTrack gives them:

- names that people on the instance chose, or that YouTrack gave when it was
  set up: fields such as `Estimación`, work item types, groups, tags, link
  types you added, and saved searches with their queries;
- its answers to what you type: the parts and suggestions of
  `issue command --dry-run` and `--assist`, and of
  `issue list --query-assist`;
- the text of its error messages, in your profile's language. Scripts should
  use the exit code.
