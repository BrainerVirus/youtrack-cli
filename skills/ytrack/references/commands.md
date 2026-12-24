# YouTrack commands

`ytrack issue command <id>... '<command>'` applies a command, as the command
dialog in the YouTrack web UI does. The last argument is the command; every
argument before it is an issue, and all of them change in one request.

## Preview, then apply

`--dry-run` prints how YouTrack parsed each part, changes nothing and exits 1
when a part is not understood. `--assist` does the same and adds YouTrack's
completions for the end of the command, each printed as the full command it
makes after `>` (with `--json`, in `suggestions`): use it for a field name or
value you only half know. Neither can be combined with `--comment` or
`--silent`.

Then run the same command without it. `--comment '<text>'` posts a comment
that everyone who can see the issue sees. `--silent` skips notifications, for
when the user asks for that; it needs the Apply Commands Silently permission,
and a 403 changes nothing: run the command ytrack prints without it if the
user agrees.

Write `<Field name> <value>`: `Assignee me`, `State In Progress`. Values with
spaces need no quotes inside the command. `ytrack project fields APP` lists
the names and values.

## What only a command does

- several issues in one request: `ytrack issue command APP-1 APP-2 APP-3 'State Fixed'`
- adding or removing one value of a multi-value field while keeping the
  others: `add Fix versions 2026.3`, `remove Fix versions 2026.2`
- anything else the YouTrack command dialog can do

Reference: https://www.jetbrains.com/help/youtrack/cloud/commands.html
