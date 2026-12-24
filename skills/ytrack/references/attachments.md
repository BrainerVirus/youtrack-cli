# Attachments

```sh
ytrack issue comment APP-123 --body 'Repro: ![](shot.png)' --attach shot.png --attach trace.html
ytrack issue download APP-123 trace.log 8-123 --comment 4-17 --clobber
```

## Upload

In a comment, `![](name)` shows an attached image inline and `[text](name)`
links to an attached file; `name` is the file's base name. A missing file
fails before anything is posted.

A warning that a file is on the issue, not the comment, still means the
comment shows it; exit 1 names the files that are neither on it nor shown. The
comment is posted in both cases, so add a missing file with
`ytrack issue attach APP-123 <file>` instead of running the command again.
`ytrack issue attachments APP-123` shows where each file is (the last column
is the comment ID).

## Download

`ytrack issue download` never overwrites a file without `--clobber`, and exits
1 naming each file that failed. A signed attachment `url` from the API needs no
separate fetch: the command downloads the same file.
