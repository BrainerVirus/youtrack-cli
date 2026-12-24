# Time tracking (work items)

```sh
ytrack work-item list APP-123 --author me --since 2026-10-01
ytrack work-item list APP-123 --json id,date,duration --jq 'map(.duration.minutes) | add'
ytrack work-item add APP-123 --duration 1h30m --text 'Code review'
ytrack work-item add APP-123 --duration 1.5h --date 2026-10-06 --type Development
ytrack work-item add APP-123 --duration 45m --type 117-0         # a type's id
ytrack work-item add TEAM-1 --duration 30m --meeting             # text "Meetings"
ytrack work-item edit APP-123 115-3 --duration 2h --text ''      # '' clears the text
ytrack work-item delete APP-123 115-3 --yes
```

The project needs time tracking turned on in its settings.

Time belongs in a work item, not in a comment: `report` adds up work items only,
and `--text` holds a one-line summary of the work.

- `--duration` takes `1h30m`, `1h 30m`, `90m`, `1.5h`, `2 hours 15 minutes`
  or a bare number of minutes. Days and weeks are refused, because their
  length depends on the instance's work schedule.
- `--date auto` (the default for `add`) is today in your work timezone:
  `timezone: Europe/Madrid` in `config.yml` when set, otherwise the system
  timezone (`TZ`). YouTrack stores the day only, at midnight UTC.
- `--type` takes a work item type from the project's time tracking settings,
  by name (case is ignored) or by id. Names follow the instance's language
  and ids do not, so a script that must run on instances in several languages
  should use the id. An unknown value lists every valid name with its id.
- `--meeting` logs meeting time: the text defaults to `Meetings`; a `--text`
  or `--type` you give still applies.
- `list` filters with `--author` (a login or `me`), `--since` and `--until`
  (`YYYY-MM-DD`, inclusive).
- `edit` changes only what you pass. `edit` and `delete` refuse unless the
  work item belongs to the issue you named; take its ID from
  `ytrack work-item list APP-123 --json id`. `delete` asks first on a
  terminal and needs `--yes` otherwise.

`--json` fields: `id`, `date`, `duration` (`{minutes, presentation}`),
`author`, `type`, `text`, `issue` and `url`. The presentation has the units
`w`, `d`, `h` and `m` whatever the instance's language.

## Reports across issues

```sh
ytrack work-item report --since 2026-10-01 --until 2026-10-31   # your time
ytrack work-item report --author jroe --project APP --since 2026-10-01
ytrack work-item report --since 2026-10-01 --json days --jq '.days[] | "\(.date) \(.duration)"'
```

```text
$ ytrack work-item report --since 2026-10-01
ISSUE    TIME
APP-123  6h 30m
APP-130  2h

DATE        TIME
2026-10-01  4h
2026-10-02  4h 30m

total	8h 30m
```

`work-item report` sums one author's work items across issues: the time per
issue (most first), per day (oldest first) and in total. `--author` takes a
login and defaults to `me`; `--since` and `--until` (`YYYY-MM-DD`,
inclusive) bound the work item dates; `--project` keeps one project's
issues. Totals are hours and minutes (`8h`, never `1d`), whatever the
instance's work schedule.

`--json` fields: `author`, `since`, `until`, `project`, `minutes`,
`duration`, `issues` (`[{issue, url, minutes, duration}]`), `days`
(`[{date, minutes, duration}]`) and `items` (the work items, with the
fields of `work-item list`).
