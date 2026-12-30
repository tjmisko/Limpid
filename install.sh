#!/usr/bin/env bash
# Install Limpid into $PREFIX/bin (default ~/.local/bin).
#
#   ./install.sh                  native viewer, command and helpers, and the
#                                 launcher entry (Linux) or Limpid.app (macOS)
#   ./install.sh --dry-run        print what would run, change nothing
#
# A viewer running from $PREFIX/bin saves and closes its pages and exits, so the
# next page opens in the new one.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
prefix="${PREFIX:-$HOME/.local}"
if [ -n "${PREFIX:-}" ]; then
  data_dir="$prefix/share"
  applications_dir="$prefix/Applications"
else
  data_dir="${XDG_DATA_HOME:-$prefix/share}"
  applications_dir="$HOME/Applications"
fi
dry_run=0

for argument in "$@"; do
  case "$argument" in
    --dry-run) dry_run=1 ;;
    -h | --help)
      sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "install: unknown option: $argument" >&2
      exit 2
      ;;
  esac
done

run() {
  if [ "$dry_run" = 1 ]; then
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    return 0
  fi
  "$@"
}

if [ "$dry_run" = 0 ]; then
  command -v cargo >/dev/null || { echo "install: Rust/Cargo is required" >&2; exit 1; }
fi

for crate in limpid-core limpid-view limpid; do
  run cargo install --path "$root/crates/$crate" --root "$prefix" --locked --force
done

# assets/limpid.desktop with the installed program's full path: a launcher may
# not have $prefix/bin on its PATH.
write_launcher_entry() {
  local line
  while IFS= read -r line; do
    case "$line" in
      Exec=*) printf 'Exec="%s" %%F\n' "$prefix/bin/limpid" ;;
      *) printf '%s\n' "$line" ;;
    esac
  done <"$root/assets/limpid.desktop" >"$1.limpid-new"
  mv -f "$1.limpid-new" "$1"
}

install_launcher() {
  local entry="$data_dir/applications/limpid.desktop"
  run mkdir -p "$data_dir/applications" "$data_dir/icons/hicolor/scalable/apps"
  run cp "$root/assets/limpid.svg" "$data_dir/icons/hicolor/scalable/apps/limpid.svg"
  # An entry without our mark is the user's own.
  if [ -e "$entry" ] && ! grep -q '^X-Limpid-Installer=true$' "$entry"; then
    echo "Kept your own launcher entry, $entry"
    return 0
  fi
  # These characters have a meaning of their own in an Exec line.
  case "$prefix" in
    *[\"\`\$%\\]*)
      echo "install: $prefix has a character a launcher entry cannot hold; skipped the entry" >&2
      return 0
      ;;
  esac
  run write_launcher_entry "$entry"
}

# Limpid works from a terminal without its app, so this is not a failure.
install_app() {
  run "$prefix/bin/limpid-view" --install-app "$applications_dir" ||
    echo "install: Limpid is not in your applications; see the message above" >&2
}

case "$(uname -s)" in
  Linux) install_launcher ;;
  Darwin) install_app ;;
esac

# The process ids of the viewers started from this prefix or its app. A
# replaced program's path ends in " (deleted)" on Linux.
running_viewers() {
  local pid program
  command -v pgrep >/dev/null || return 0
  for pid in $(pgrep -U "$(id -u)" -x limpid-view || true); do
    program="$(readlink "/proc/$pid/exe" 2>/dev/null || ps -o comm= -p "$pid" 2>/dev/null || true)"
    case "${program% (deleted)}" in
      "$bin_dir/limpid-view" | "$prefix/bin/limpid-view" | "$applications_dir/Limpid.app/"*) echo "$pid" ;;
    esac
  done
}

# On SIGTERM a viewer saves and sends every page, then exits. One that cannot
# save a page stays open; it is never killed, which would lose the page.
stop_viewers() {
  local bin_dir pids deadline
  bin_dir="$(cd "$prefix/bin" && pwd -P)"
  pids="$(running_viewers)"
  [ -n "$pids" ] || return 0
  # One may exit by itself before the signal reaches it.
  # shellcheck disable=SC2086
  kill -TERM $pids 2>/dev/null || true
  deadline=$((SECONDS + ${LIMPID_STOP_TIMEOUT:-15}))
  while [ -n "$(running_viewers)" ]; do
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "install: the running viewer did not close, so it is still the old version; a page may have failed to save. Look at its message, then quit it" >&2
      return 0
    fi
    sleep 0.1
  done
  echo "Saved and closed the running viewer; the next page opens in the new one"
}

run "$prefix/bin/limpid-core" grammars sync
# Last: the install may have been started from the viewer (`:!./install.sh`).
run stop_viewers
if [ "$dry_run" = 1 ]; then
  echo "Dry run: nothing was installed"
else
  echo "Installed Limpid in $prefix/bin"
fi
