#!/bin/sh
# Question 6: time to first window and memory, one page and three pages.
# Usage: ./bench.sh RUNS   (binary at $PROTO, as in run.sh)
# Prints one line per run: case, ms to first window mapped, ms to all loads
# finished, and RSS and PSS summed over this process and every descendant
# two seconds after the last load.
set -u
here=$(cd "$(dirname "$0")" && pwd)
proto=${PROTO:-$here/target/release/limpid-web-security-proto}
runs=${1:-5}
site=$here/pages/site
one="$site/q1.html"
three="$site/q1.html $site/q4.html $site/q5.html"
xdg=$here/target/xdg/bench
mkdir -p "$xdg/data" "$xdg/cache" "$xdg/state"
bench() {
  label=$1
  shift
  i=0
  while [ "$i" -lt "$runs" ]; do
    start=$(date +%s%N)
    XDG_DATA_HOME=$xdg/data XDG_CACHE_HOME=$xdg/cache XDG_STATE_HOME=$xdg/state \
      timeout 60 "$proto" --bench --start-ns "$start" "$@" < /dev/null 2>/dev/null |
      awk -v label="$label" '
        /^time first-window-mapped/ { mapped = $3 }
        /^time first-window-painted/ { painted = $3 }
        /^time all-loads-finished/ { loaded = $3 }
        /^memory bench-settled/ { mem = $3 " " $4 " " $5 }
        END { print label, "mapped=" mapped, "painted=" painted, "loaded=" loaded, mem }'
    i=$((i + 1))
  done
}
bench one-page $one
bench three-pages $three
bench three-pages-shared-process --share-process $three
