# YouTrack REST API through `ytrack api`

For what no `ytrack` command covers: a command checks values and reads the
result back, `ytrack api` does not.

```sh
ytrack api /users/me --fields login,fullName
ytrack api /issues/APP-123 --fields 'idReadable,summary,customFields(name,value(name))'
ytrack api /issues -X GET -f query='project: APP #Unresolved' --fields idReadable,summary --paginate
ytrack api /admin/projects --fields shortName,name --paginate
ytrack api /issues/APP-123/comments -f text='Posted through the API'   # POST: adds a comment
ytrack api /commands --input command.json
```

- The path may omit `/api`: `/issues`, `issues` and `/api/issues` are the same.
- `--fields` sets YouTrack's `fields=` projection. Without it YouTrack sends
  only `$type` and `id`; name every attribute you need, nesting with
  parentheses: `reporter(login,fullName)`.
- `-f key=value` adds a string parameter, `-F key=value` a typed one (`true`,
  `false`, `null` and integers become JSON; `@file` reads a file). Keys nest:
  `-F 'project[id]=0-0'`.
- `-X GET` sends the parameters in the query string; without `-X` they go in a
  JSON body, with `Content-Type: application/json` added for you. A request
  whose only parameters read (`query`, `fields`, `customFields`, `$top`,
  `$skip`) is refused without `-X` rather than sent as a POST.
- `--paginate` (GET only) follows `$skip`/`$top` and prints one JSON array.
- `--jq '<expr>'` filters the response; it does not need `--json` here.
- `--include` prints the status line and headers before the body.
- `--debug` logs each request on stderr with the token redacted.

Reference: https://www.jetbrains.com/help/youtrack/devportal/youtrack-rest-api.html
