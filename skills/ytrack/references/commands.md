# YouTrack commands

`ytrack issue command <id>... '<command>'` applies a command, as the command
dialog in the YouTrack web UI does. The last argument is the command; every
argument before it is an issue, and all of them change in one request.

## Safe workflow

1. Preview: `ytrack issue command APP-123 'State Fixed' --dry-run`. It prints
   how YouTrack parsed each part and exits 1 when a part is not understood.
2. Apply the same command without `--dry-run`. Add `--comment '<text>'` to
   explain the change (everyone who can see the issue sees the comment) and
   `--silent` to skip notifications when the user asks for it. `--silent`
   needs the Apply Commands Silently permission; a 403 changes nothing: run
   the command ytrack prints without it if the user agrees, or ask the
   project's admin.
3. Check the result: `ytrack issue view APP-123 --json state,assignee,customFields`.

`--dry-run` cannot be combined with `--comment` or `--silent`.

`--assist` is `--dry-run` plus YouTrack's completions for the end of the
command, each printed as the full command it makes after `>` (with `--json`,
in `suggestions`). Use it to find a field name or value:
`ytrack issue command APP-123 'State Fi' --assist`.

## Field names

Write `<Field name> <value>`: `Assignee me`, `State Fixed`,
`Priority Critical`. Field names are the project's own
(`ytrack project fields APP`). Values with spaces need no quotes inside the
command: `State In Progress`.

## When to use a command instead of `ytrack issue edit`

`ytrack issue edit` writes through the REST API and needs no keywords:
`--field 'Name=Value'`, `--assignee`, `--add-tag`, `--remove-tag`,
`--summary` and `--description`. Use `ytrack issue command` for:

- several issues in one request: `ytrack issue command APP-1 APP-2 APP-3 'State Fixed'`
- adding or removing one value of a multi-value field without replacing the
  others (`add Fix versions 2026.3`, `remove Fix versions 2026.2`;
  `--dry-run` first)
- anything else the YouTrack command dialog can do

Links go through `ytrack issue link` and `ytrack issue unlink`, not a command.

Reference: https://www.jetbrains.com/help/youtrack/cloud/commands.html
