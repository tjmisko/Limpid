#!/bin/sh
# Run the prototype once and show what reached the logging server.
# Usage: ./run.sh NAME [proto arguments...]
# Needs `python3 server.py target/logs/server.log` running, and the binary at
# $PROTO (default target/release/limpid-web-security-proto).
set -u
here=$(cd "$(dirname "$0")" && pwd)
name=$1
shift
proto=${PROTO:-$here/target/release/limpid-web-security-proto}
out=$here/target/logs/$name
xdg=$here/target/xdg/$name
mkdir -p "$out" "$xdg/data" "$xdg/cache" "$xdg/state"
: >| "$here/target/logs/server.log"
XDG_DATA_HOME=$xdg/data XDG_CACHE_HOME=$xdg/cache XDG_STATE_HOME=$xdg/state \
  timeout 60 "$proto" "$@" >| "$out/proto.log" 2>&1 < /dev/null
echo "exit $?" >> "$out/proto.log"
cp "$here/target/logs/server.log" "$out/server.log"
