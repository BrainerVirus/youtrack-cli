#!/bin/bash
# Benchmarks ytrack builds against local fake YouTrack servers, over HTTP and HTTPS.
# usage: bench.sh NAME=BINARY...   (the first is the baseline; needs go, hyperfine and jq)
# Every case first checks that all builds print the same bytes, and stops if they do not.
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d)
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true; rm -rf "$tmp"' EXIT
unset YTRACK_HOST YTRACK_TOKEN
export YTRACK_CONFIG_DIR=$tmp/config YTRACK_CACHE_DIR=$tmp/cache YTRACK_NO_UPDATE_NOTIFIER=1

serve() { # serve NAME [VAR=VALUE...]
  local name=$1
  shift
  env PARITY_SERVE=1 "$@" "$tmp/fakeserver" -test.run TestServe -test.timeout 0 >"$tmp/$name" 2>&1 &
  pids+=($!)
  until grep -q READY "$tmp/$name"; do sleep 0.05; done
}

use() { read -r _ YTRACK_HOST YTRACK_TOKEN < <(grep READY "$tmp/$1"); export YTRACK_HOST YTRACK_TOKEN; }

bench() { # bench RUNS TITLE ARGS...
  local runs=$1 title=$2 spec want=
  shift 2
  local cmds=()
  for spec in "${builds[@]}"; do
    got=$({ "${spec#*=}" "$@" 2>&1 || echo "exit $?"; } | sha256sum)
    [ -z "$want" ] && want=$got
    if [ "$got" != "$want" ]; then
      echo "$title: ${spec%%=*} prints something else:"
      { "${spec#*=}" "$@" 2>&1 || true; } | head -5
      exit 1
    fi
    cmds+=(-n "${spec%%=*}" "${spec#*=} $*")
  done
  hyperfine -N --warmup 20 -r "$runs" --export-json "$tmp/r.json" "${cmds[@]}" >/dev/null 2>&1
  printf '\n%s\n' "$title"
  local i=0
  for spec in "${builds[@]}"; do
    rss=$({ /usr/bin/time -f %M "${spec#*=}" "$@" >/dev/null; } 2>&1 | tail -1)
    jq -r --argjson i $i --arg rss "$rss" '.results as $r | $r[$i] | [.command, (.mean*1000), (.stddev*1000), (.median*1000), ($r[0].mean/.mean), ($rss|tonumber/1024)] | @tsv' "$tmp/r.json" |
      awk -F'\t' '{printf "  %-14s mean %6.2f ms  sd %5.2f  median %6.2f  %5.1fx  %5.1f MB\n", $1, $2, $3, $4, $5, $6}'
    i=$((i + 1))
  done
}

builds=("$@")
(cd ../.. && go test -c -o "$tmp/fakeserver" ./test/parity)
export HOME=$tmp # only now: go keeps its module cache under HOME
serve small
serve big PARITY_ISSUES=2000
serve small-tls PARITY_TLS_CERT="$tmp/small.pem"
serve big-tls PARITY_ISSUES=2000 PARITY_TLS_CERT="$tmp/big.pem"
cat /etc/ssl/certs/ca-certificates.crt "$tmp/small.pem" "$tmp/big.pem" >"$tmp/roots.pem"

echo "load $(cut -d' ' -f1-3 /proc/loadavg)"
echo 'binary size'
for spec in "${builds[@]}"; do printf '  %-14s %6.2f MB\n' "${spec%%=*}" "$(stat -c %s "${spec#*=}" | awk '{print $1/1e6}')"; done
bench 300 'issue list --help' issue list --help
use small
bench 300 'issue list, HTTP' issue list --all
use big
bench 80 'issue list, 2000 issues in 21 requests, HTTP' issue list --limit 0
export SSL_CERT_FILE=$tmp/roots.pem
use small-tls
bench 100 'issue list, HTTPS' issue list --all
bench 100 'issue list --json with every field, HTTPS' issue list --all --json id,idReadable,summary,description,project,state,priority,assignee,reporter,created,updated,resolved,tags,url,customFields
use big-tls
bench 60 'issue list, 2000 issues in 21 requests, HTTPS' issue list --limit 0
echo "load $(cut -d' ' -f1-3 /proc/loadavg)"
