# Hosts and auth

```sh
ytrack auth status                               # logged-in hosts; the active one is marked
ytrack auth status --json host,url,active,login,state
ytrack auth switch --host acme.youtrack.cloud    # change the default host
ytrack auth paths                                # folders tied to each host
```

`auth switch` and `auth paths add` change which instance the user's later
commands reach, so run them only when the user asks; `--host` does the job for
one command.

## Which host a command uses

`--host`, else the host of an issue URL, else `YTRACK_HOST`, else the host
whose `ytrack auth paths` match the current folder (or, in a git worktree,
its main checkout), else the default host.

When the folder or the default host picks a host without the issue's project
and exactly one other logged-in host has it, ytrack uses that host and prints
`using <host> for APP-* (...)` on stderr; no `--host` needed. It remembers the
answer for a week: if a project was created or moved since, delete
`projects.json` in `~/.cache/ytrack/` (or `$YTRACK_CACHE_DIR`).

## An issue is not found

The error names the host that answered and why it was chosen. It ends with
`try --host <a> or --host <b>` when several other hosts have the project, or
with `--host <host>` when a host tied to other folders may have it (the same
for a pasted URL on such a host): in that case `ytrack auth status` lists the
hosts to choose from. Other errors are not about the host, so changing it does
not help.

`ytrack auth status` exits 4 when any logged-in host has no token or a
rejected one, even if the active host works.
