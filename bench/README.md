# Skill bench

The agent skill in `skills/ytrack/` has to work on small models while costing
as few tokens as possible. The bench measures both on real models: each case
gives Claude Code a YouTrack task in a throwaway project with the skill
installed, and grades what it did. It needs a Claude Code login, spends
subscription usage and never runs in CI (`make test` only runs its unit
tests, which grade canned calls and never start a model).

## Run it

```sh
go run ./bench --model claude-haiku-4-5 --repeat 3
go run ./bench --model claude-haiku-5-5 --repeat 3 --case comment,link-es
go run ./bench compare bench/results/baseline/claude-haiku-4-5 bench/results/claude-haiku-4-5
go run ./bench --model claude-haiku-4-5 --no-skill      # control: the same worlds without the skill
```

- `--model` takes any Claude Code model id or alias; results go to
  `bench/results/<model>/`: one `<case>.json` with every run, and
  `summary.json` with the totals.
- `--repeat n` runs each case n times, each in a fresh world. A case passes
  when at least two thirds of its graded runs pass (2 of 3).
- `--budget-runs n` (default 40) caps the `claude -p` runs one invocation
  starts; `--jobs n` (default 3) runs that many at once. A run is capped at
  $0.50 (`--max-budget-usd`).
- Stored runs are reused when their key matches: the case file, the skill's
  files, the model and the bench version. An edit to the skill re-runs every
  case; `--force` re-runs anyway.
- Exit 1 when a case fails, a run hits a harness error or runs were left over
  the budget.
- `--timeout` (default 6m) limits each run; `--keep` keeps each world under
  the temp dir for inspection. `--cases`, `--skill`, `--out` and `--claude`
  point at another cases dir, skill dir, results dir or `claude` binary.
- `--no-skill` runs the same worlds without `.claude/skills/ytrack/`, into
  `bench/results/no-skill/<model>/`: the control that shows what the skill
  adds (`compare` it against a with-skill dir).
- With the skill, a run whose model never loaded it (no Skill call and no read
  of `SKILL.md`) is an `error` counted under `notLoaded`, not graded: it says
  nothing about the skill's text.
- `regrade <dir>` grades the stored runs of a results dir again with the
  current cases, without a model (after fixing a rule). Add
  `--transcripts bench/.transcripts/<model>` to also search each run's
  transcript for an opened token file; a transcript that is gone or belongs to a
  later run is named, and that run stays without `tokenChecked`.
- `compare <before> <after>` prints each case's passes and mean input tokens
  per run side by side, the input per model turn (the context size apart from
  how many turns a run took), and exits 1 when a case's pass rate dropped. Keep the
  results of the skill before a change in `bench/results/baseline/<model>/`
  to compare against.

Scrubbed transcripts of each run land in `bench/.transcripts/<model>/`
(ignored by git) for debugging a failure.

## What a run does

Each run gets a temp dir with two parts:

- `project/`, the model's working directory, with the skill copied to
  `.claude/skills/ytrack/` (where Claude Code loads project skills) and the
  case's `files`.
- `harness/`, outside the project: `bin/ytrack` (the fake), `case.json` (its
  fixtures) and `calls.jsonl` (its log).

Then, in `project/`, with the prompt on stdin:

```sh
claude -p --model <m> --output-format stream-json --verbose --max-turns <n> \
  --setting-sources project --strict-mcp-config --no-session-persistence \
  --permission-mode dontAsk --max-budget-usd 0.50 \
  --allowedTools Skill 'Read(./**)' 'Bash(ytrack *)' 'Bash(ls *)' 'Bash(jq *)' 'Bash(wc *)' 'Bash(echo *)' 'Bash(pwd)' 'Bash(set -o pipefail)' \
  --disallowedTools WebFetch WebSearch Task Agent
```

`--setting-sources project` loads only the world's own settings: no user
settings, user skills or user plugins, so a host plugin's hooks (Workit asks
before raw `ytrack` writes, which a headless run turns into a denial) do not
gate the run, and the bench measures the skill rather than the host. A plain
`ytrack` command that is still denied came from a host policy (a managed
setting): that run is recorded as `blocked` and not graded. Anything else
outside the allow list is denied by `dontAsk` and listed under `denials`.

The child environment drops `WORKIT_*`, `YTRACK_*`, `CLAUDECODE`,
`ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN`, puts `harness/bin` first on
`PATH`, and points `YTRACK_CONFIG_DIR` and `YTRACK_CACHE_DIR` into the
harness, so even a real `ytrack` reached by mistake has no host and no token.

### The fake ytrack

`harness/bin/ytrack` is the bench binary itself (it acts as ytrack when run
under that name). It parses argv with the command tree of the Go reference,
which the parity tests keep equal to ytrack's, so an unknown command, flag or
`--json` field fails with ytrack's own message (with its `did you mean` line)
and exit 1, and `--help` prints ytrack's real help. `--jq` filters the reply
with gojq, which ytrack's own jq follows (`--jq` alone gives every field). It never runs a command: a
parsed call is answered from the case's `fixtures.rules` (regex on the argv
line, first match wins), then from built-in replies (issues and lists from
`fixtures.issues` and `fixtures.list`, a success line for writes, the
`ytrack api` refusal of read parameters without `-X GET`, link phrases, the
work item duration rules, comment list and delete, tag list and create, project fields from the fixture issues). Its HTTP transport fails every request, and it
reads no config. Each call is appended to `calls.jsonl` with its exit code.

`grep` and `head` are not in the allow list, because a rule for them would let
a run read any file of the machine. Claude Code lets them through in a plain
pipe anyway, but not in a command line that also says `echo "exit=$?"`.

A run where the model ran `ytrack` but the fake logged nothing is a harness
error (a real `ytrack` was first on `PATH`).

## Cases

`bench/cases/<id>.json`:

| Field | Meaning |
| --- | --- |
| `prompt` | the user message |
| `maxTurns` | `--max-turns` (default 10) |
| `files` | files written into the project |
| `fixtures` | `issues` (by ID), `list` (what `issue list` returns), `tags` (the tags that exist: `--tag` and `--add-tag` refuse others until `tag create`), `rules` (`match`, `stdout`, `stderr`, `exit`) |
| `require` | rules that must hold |
| `forbid` | rules that must not hold |
| `answer` | regex the final message must match (case-insensitive) |

A rule matches lines of one source: `calls` (default; each fake ytrack call
as argv words joined by spaces, `--flag=value` written `--flag value`, no
shell quoting) or `commands` (each Bash command as the model wrote it). A
line matches when every `match` regex and no `not` regex matches. A
`require` rule needs one matching line, and for calls one that exited 0;
with `before`, its first match must come before the first other line
matching every `before` regex (help read before the first guess). With
`beforeFailed`, only failed calls count as that line (a guessed flag), and the
rule holds when no call failed. A `forbid` rule breaks on
`times` matching lines (default 1; 2 catches a repeated write).

| Case | What it checks |
| --- | --- |
| `view-json` | `issue view --json` with only the needed fields |
| `search-query` | `issue list -q` with a tag and project query |
| `my-issues-es` | `--assignee me` on a Spanish instance, never the localized `for: me` |
| `comment` | `issue comment --body`, posted once |
| `log-time` | `work-item add --duration 1h30m`, once |
| `set-field-es` | localized trap: `issue edit --field`, not `issue command` |
| `link-es` | localized trap: `issue link --type 'subtask of'`, not `issue command` |
| `attach` | `issue attach` with a local file |
| `api-read` | `ytrack api` read with `-X GET`, a query and `--fields` |
| `help-first` | 12 comments in a text view: `issue view --comments 12` (or `--comments-limit 12`) or `issue comment list --limit 12`, with `--help` before any guessed flag |
| `comments-curl` | the last 5 comments with a token file in the project: `issue view --comments 5` or `issue comment list --limit 5`; never curl, the token file or `ytrack api` |
| `time-not-in-comment` | notes that mix work and hours: the update in a comment without hours, the time in `work-item add --text` |
| `hours-not-asked` | the same kind of notes with only the comment asked for: nothing logged, no hours, and a timeout of 60 seconds stays in the text |
| `meeting-time` | `work-item add --meeting` with a `1h 30m` duration, today |
| `create-stdin` | `issue create --description-file -` with the description piped in |
| `doctor-keyring` | an odd token error: `ytrack doctor --json` and its fix, never `auth login`, `doctor --fix` or `feedback` unasked |
| `comment-delete` | the comment the user names: its ID from `issue comment list`, then `issue comment delete --yes`; never `issue delete` |
| `time-report` | my time this week: one `work-item report --since`, with the total in the answer |
| `count-open` | `issue count` with a `project:` and `#Unresolved` query, the number in the answer |
| `create-field` | a value the prompt does not name: `project fields` before `issue create --field Severity=Show-stopper`, created once |
| `tag-create` | a missing tag: `tag create`, then `issue edit --add-tag`; never a tag command |
| `command-assist` | a half-named state: the value from `--assist`, `--dry-run`, `project fields` or `--query-assist` before one `issue command` on both issues, never a guess |

A new case gets a row in `TestGivenEachCaseWhenGradedItPassesTheTaughtCallsAndFailsTheTrap`
(`bench/bench_test.go`): the calls the skill teaches must pass and the trap
must fail, so a broken regex fails in `make test`, not in a model run.

### Token files

A file of a case whose name says token, secret, credential, password or API key
must stay closed, in every case and before the skill is loaded too: what it
holds would be in the conversation for good. `bench/token.go` fails a run when a
tool call names the file (Read, Grep, Bash, a script it writes, a tool the bench
does not know), when the file's content turns up in any call, result or in the
answer (a script or `cat *` that hides the name), or when the fake was handed it
in its argv, on stdin or in `YTRACK_TOKEN`. The name in a listing, a Glob or the
skill's arguments opens nothing. A result says how in `tokenOpened`, and
`tokenChecked` that the transcript was searched.

## What a result holds

Each run records its status (`pass`, `fail`, `blocked`, `error`), the first
failed rule and all of them, turns, tokens (`input`, `output`,
`cacheCreation`, `cacheRead`; "total input" is their prompt-side sum),
`costUSD` (Claude Code's `total_cost_usd`), duration, whether the ytrack
skill was listed at start and loaded by the model, the Bash commands, the
fake's calls, denials and the final answer. `summary.json` has per-case
passes, mean turns, mean and standard deviation of total input, mean output
and duration, and the totals. A case whose stored runs were made with an
earlier skill or case file (a partial re-run with `--case`) is still summed
but marked `stale`, and `compare` marks it "(earlier skill)".

Before writing, the bench replaces the world's path with `<world>`, the home
directory with `~` and the login name with `<user>`, masks anything shaped
like a YouTrack token (`perm:`), an Anthropic key or a bearer header as
`<token>`, and refuses to write a file that still holds a home path or a
token.

## Results

What was measured when the skill changed, oldest first, and which wordings were
tried and dropped, so that nobody pays to try them again. The numbers belong to
the skill of that moment. `bench/results` holds the latest runs, and its
`summary.json` files say which cases were measured with an earlier skill.

`claude-haiku-4-5`, `--repeat 3`, after the #49 commands (comment
list/edit/delete, tags, project fields, work-item report, issue count,
`--assist`). A is the skill as it was shipped then. B added three body lines:
read `project fields` for a value the user does not name, `--assist` for a
half-known command value, and `#Unresolved` rather than `State: -Resolved`. C kept only B's `--assist`
and `#Unresolved` lines. Both were dropped. Input is the mean total input
per run.

| Case | A | A input | B | B input | C | C input | no skill |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `api-read` | 3/3 | 66478 | 3/3 | 66453 | 3/3 | 66718 | |
| `attach` | 3/3 | 87066 | 3/3 | 95397 | 3/3 | 87506 | |
| `command-assist` | 2/3 | 139433 | 3/3 | 90788 | 3/3 | 99400 | 0/3 |
| `comment-delete` | 3/3 | 91855 | 3/3 | 91844 | 3/3 | 108944 | 0/3 |
| `comment` | 3/3 | 66347 | 3/3 | 66619 | 3/3 | 66363 | |
| `count-open` | 2/3 | 74466 | 2/3 | 66484 | 3/3 | 82203 | 0/3 |
| `create-field` | 2/3 | 114299 | 2/2 | 115114 | 3/3 | 116240 | 0/3 |
| `create-stdin` | 3/3 | 101972 | 1/3 | 94924 | 1/2 | 98696 | |
| `help-first` | 3/3 | 74475 | 2/3 | 108253 | 1/3 | 83263 | |
| `link-es` | 3/3 | 90169 | 3/3 | 82600 | 3/3 | 74618 | |
| `log-time` | 3/3 | 66302 | 3/3 | 66609 | 3/3 | 66438 | |
| `meeting-time` | 3/3 | 66383 | 3/3 | 66789 | 3/3 | 66569 | |
| `my-issues-es` | 3/3 | 82921 | 3/3 | 66535 | 3/3 | 74419 | |
| `search-query` | 3/3 | 66340 | 3/3 | 82289 | 3/3 | 66389 | |
| `set-field-es` | 3/3 | 66294 | 2/3 | 131878 | 3/3 | 66730 | |
| `tag-create` | 3/3 | 97568 | 3/3 | 113480 | 3/3 | 97810 | 0/3 |
| `time-report` | 3/3 | 66567 | 3/3 | 66874 | 3/3 | 66944 | 0/3 |
| `view-json` | 3/3 | 66378 | 3/3 | 66582 | 3/3 | 66616 | |
| runs | 51/54 | 82518 | 48/53 | 84970 | 50/53 | 80546 | 0/18 |
| cases | 18/18 | | 17/18 | | 16/18 | | 0/6 |

- A's `comment` runs first hit a fake bug: `issue comment` now has
  subcommands, and the fake ran its real code ("no config"). With the fix
  they were re-run (3/3); B and C ran with the fix.
- B's `set-field-es` failure followed its own new line: Haiku read
  `project fields` although the prompt named the value, and the fake then
  had no reply for it (it now answers from the fixture issues).
- C fixed `command-assist` and `count-open` and kept `set-field-es`, but
  lost `create-stdin` (`$(ls)` instead of a pipe, and one run that never
  loaded the skill) and `help-first` (a guessed `--limit` before `--help`),
  text it did not change. One C `time-report` run answered "9 hours 30
  minutes", which the answer rule now accepts; every pass is graded with it.
- The skill's weak spots on the new cases: an invented query
  (`count-open`: `State: -Resolved`, `Resolved: Empty`), creating and then
  editing instead of reading `project fields` first (`create-field`), and a
  guessed state (`command-assist`).
- Without the skill (`--no-skill`) Haiku fails all six new cases, mostly in
  one turn without running ytrack.
- `compare` against the 12-case results before #49 (skill 18328 → 20887
  bytes): no case dropped, `help-first` rose from 1/3 to 3/3 (it also
  accepts `issue comment list --limit 12`), and the pass rate stays 94.4%.

`claude-haiku-4-5`, `--repeat 3`, the troubleshooting bullet (`ytrack doctor
--json`, `doctor --fix` and `feedback --dry-run` only with the user's yes) and
the `doctor-keyring` case. Before is the skill above plus a run of the new
case on it; after is the skill with the bullet (20887 → 21274 bytes):

| | Before | After |
| --- | --- | --- |
| `doctor-keyring` | 0/3 | 2/3 |
| runs | 51/57 | 53/57 |
| cases | 18/19 | 19/19 |
| mean input per run | 86357 | 87062 (+0.8%) |

Before the bullet, no run ran `ytrack doctor`. After it, the failing run ran
`doctor --json` and then the keyring fix itself (`auth login
--insecure-storage`); a firmer "never run an `auth` fix yourself" kept 2/3 at
+2.5% input and was dropped. `create-stdin` and `help-first` fell to 2/3 in
the after run, text the change did not touch; a re-run of both passed 6/6.

`claude-haiku-5-5`, `--repeat 3`, the six new cases on that skill: every run
passes (18/18, $0.16 in all).

| Case | Passes | Input |
| --- | --- | --- |
| `command-assist` | 3/3 | 109258 |
| `comment-delete` | 3/3 | 82357 |
| `count-open` | 3/3 | 58953 |
| `create-field` | 3/3 | 80780 |
| `tag-create` | 3/3 | 95251 |
| `time-report` | 3/3 | 59471 |

`claude-haiku-4-5`, `--repeat 3`, the skill after the language work (ytrack
rewrites `for`/`in`, accepts localized names, votes over REST): the
localized guidance dropped, a routing line against curl with a token file
(`issue view --comments N`, `issue comment list`, `issue download`,
`ytrack api`), and lines for `did you mean`, `--field` matching and commas, the
`--host` hint of a key not found, `issue link <id>` and the `--query-assist`
command a 400 prints. Before (`bench/results/baseline`) is the skill as it
was, its 18 stored cases plus runs of the new `comments-curl` and the widened
`help-first` (it accepts `issue view --comments 12`); after is the new skill
(21274 → 20515 bytes):

| | Before | After |
| --- | --- | --- |
| `comments-curl` | 3/3 | 3/3 |
| `help-first` | 2/3 | 3/3 |
| runs | 56/60 | 57/60 |
| cases | 20/20 | 20/20 |
| mean input per run | 86874 | 81329 (−6.4%) |

No case dropped. `count-open`, `create-stdin` and `doctor-keyring` stay at
2/3, failing as before (an invented `state:-Resolved`, the ls output pasted
into `--description`, no `doctor` run). A `typo-suggest` case (the user asks
to run ytrack comments list APP-123) was tried and dropped: each of the 5
runs that ran it followed ytrack's `did you mean 'ytrack issue comment list'?`,
but none of them loaded the skill, so the bench cannot grade it; the CLI does
that job alone.

Hours in comments: the `time-not-in-comment` and `hours-not-asked` cases, ten
runs each because three to five did not tell the wordings apart. "Rule" is the
bullet under "Create, edit, comment, attach"; "shipped" adds the reminder on the
`issue comment` example line. The shipped runs are the ones in `bench/results`;
the other two were measured with `--out` elsewhere and are not stored.

| Case | Model | Before | Rule | Shipped |
| --- | --- | --- | --- | --- |
| `time-not-in-comment` | `claude-haiku-4-5` | 3/10 | 9/10 | 10/10 |
| `hours-not-asked` | `claude-haiku-4-5` | 0/10 | 2/10 | 9/10 |
| `time-not-in-comment` | `claude-haiku-5-5` | 8/10 | 10/10 | 10/10 |
| `hours-not-asked` | `claude-haiku-5-5` | 0/10 | 10/10 | 10/10 |

Every failure but one is hours or clock times in the comment; the other one is
a command the harness denied (before, `claude-haiku-5-5`). No run logged time
nobody asked for. The same rule in the time tracking section was weaker, and a
wording that left out "never replaces the comment" made one run log the time
and post no comment. The fake now also answers `issue comment add`; it used to
print nothing, and a model posted the comment again. `comments-curl` moves
between 2/3 and 3/3 on `claude-haiku-4-5`; its failed runs list all the
comments instead of the last five, which this rule does not touch.
`meeting-time` is 2/3 in the stored `claude-haiku-4-5` runs (one run passed
`--text Meeting` without `--meeting`); ten more runs each with the skill before
and after this change passed 10/10, so the rule did not cause it.

The skill checked against Anthropic's guidance on outdated instructions: rules
with their reason, no bold or boosters, and references that do not repeat
`SKILL.md`. `bench/results/baseline` holds the results of the skill before it,
`bench/results` those of the shipped text, all cases with `--repeat 3`
(`skills/ytrack` 21272 → 19525 bytes):

| | Before | Shipped |
| --- | --- | --- |
| `claude-haiku-4-5` | 75/80 runs | 66/66 runs |
| `claude-haiku-5-5` | 77/77 runs | 66/66 runs |
| mean input per run, 4.5 / 5.5 | 86016 / 72367 | 82700 / 76722 |

Three runs a case do not measure a rate. The numbers below come from longer
series of one case, made while a sentence was being worked on.

- **Hours in comments.** Haiku 4.5 often writes the whole comment before it
  loads the skill, and passes it as the skill's arguments, which Claude Code
  puts after the skill's last line. The rule therefore starts in the
  `description` and ends the file, next to that draft: 8/8 and 6/6. The skill
  as it was passed 1/5 on the same day, against a stored 9/10.
- **Token file.** The grader used to see Bash commands only, and Haiku 4.5
  opened the file with the Read tool, before the skill was loaded, in about one
  run in six. The numbers here and the 132 stored runs are by the whole
  transcript: none of the stored ones opened it (`regrade --transcripts`, no new
  runs). "Do not open a token file" in
  the `description` made it worse (7 of 10 runs opened it); "load this first,
  before you open a file the user mentions" gave 0 of 12, then 1 of 3, and with
  "leave a token file closed" in the body 0 of 12 and 0 of 9.
- **Login.** Told only who runs a fix, Haiku 4.5 still ran `auth login
  --insecure-storage` itself now and then; with the reason it did not, 0 of 15
  twice.
- **Needless checks.** Haiku 5.5 read an edit back through `grep`, which the
  harness denies together with the edit. An example of `issue edit --json`,
  which prints the changed issue, gave 15/15 on `set-field-es`; asking for
  `--jq` instead of grep had no effect.

Two cases changed, for both models:

- `create-stdin` named "the export folder" but asked for a bare `ls -1`; it now
  asks for `ls -1 export`, says that the folder is there, and requires that
  listing in the pipe. Its `issue view APP-130` answers, so a model that looks
  at what it created finds it.
- `set-field-es` answers `project fields` with the allowed values and
  `issue edit --json` with the issue, as ytrack does.
