#!/usr/bin/env bash
# Tests for get.sh, the one-line installer. Needs no network and no real
# limpid build: it packs fake release tarballs, serves them through a file://
# LIMPID_RELEASE_URL, and runs get.sh with a temporary HOME, TMPDIR and a PATH
# that holds only the tools get.sh needs plus stubs for gh, cc, git and claude.
#
#   scripts/test-get.sh
#
# Every test runs once per available shell (sh, and dash when installed).
#
# The expected text holds literal ~ and $HOME, and ls is enough for the
# fixture's own file names.
# shellcheck disable=SC2012,SC2016,SC2088
set -u

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GET="$root/get.sh"
ISSUE_PREFIX="https://github.com/tjmisko/limpid/issues/new?title="
TARGETS="aarch64-apple-darwin x86_64-apple-darwin x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu"

work="$(mktemp -d "${TMPDIR:-/tmp}/limpid-test-get.XXXXXX")"
work="$(cd "$work" && pwd -P)"
trap 'rm -rf "$work"' EXIT

passed=0
failed=0
case_number=0
problems=()

# --- fixtures ----------------------------------------------------------------

# A PATH with only what get.sh needs, so the machine's own cc, git, gh and
# claude cannot leak into a test.
tools="$work/tools"
mkdir "$tools"
for tool in cat od awk tail cut rm uname sysctl curl mktemp sha256sum shasum \
  tar gzip sed sort tr mkdir cp chmod xattr mv id grep ldd; do
  tool_path="$(command -v "$tool" 2>/dev/null)" || continue
  ln -s "$tool_path" "$tools/$tool"
done

write_script() {
  cat >"$1"
  chmod 755 "$1"
}

stubs="$work/stubs"
mkdir "$stubs"
write_script "$stubs/gh" <<'EOF'
#!/bin/sh
printf '%s\n' "gh $*" >>"$GH_LOG"
case "${1:-} ${2:-}" in
  "auth status") exit "${FAKE_GH_AUTH:-1}" ;;
  "issue create")
    echo "https://github.com/tjmisko/limpid/issues/999"
    exit 0
    ;;
esac
exit 1
EOF

toolchain_stubs="$work/toolchain"
mkdir "$toolchain_stubs"
write_script "$toolchain_stubs/cc" <<'EOF'
#!/bin/sh
exit 0
EOF
cp "$toolchain_stubs/cc" "$toolchain_stubs/git"

claude_stubs="$work/claude"
mkdir "$claude_stubs"
cp "$toolchain_stubs/cc" "$claude_stubs/claude"

# A tar that warns on stderr, as GNU tar does about a macOS archive's
# extended headers, and then does its work.
noisy_tar_stubs="$work/noisy-tar"
mkdir "$noisy_tar_stubs"
write_script "$noisy_tar_stubs/tar" <<EOF
#!/bin/sh
echo "tar: Ignoring unknown extended header keyword 'LIBARCHIVE.xattr.com.apple.provenance'" >&2
exec "$tools/tar" "\$@"
EOF

checksum_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  else
    shasum -a 256 "$1" | awk '{ print $1 }'
  fi
}

# make_release DIR [EXTRA_FILE]: four tarballs and a SHA256SUMS. The fake
# binaries record their name and arguments in $LIMPID_TEST_LOG. The one named
# in FAKE_CANNOT_START fails the way a program this system cannot run does;
# FAKE_LIMPID_EXIT and FAKE_CORE_EXIT are for what get.sh runs after that.
make_release() {
  local dir=$1 extra=${2:-} payload="$work/payload.$$.$RANDOM" target name
  mkdir -p "$dir" "$payload"
  for name in limpid limpid-core limpid-view; do
    write_script "$payload/$name" <<EOF
#!/bin/sh
printf '%s\n' "$name \$*" >>"\$LIMPID_TEST_LOG"
case "\${1:-}" in
  --help | instructions)
    if [ "\${FAKE_CANNOT_START:-}" = $name ]; then
      echo "$name: /lib/x86_64-linux-gnu/libc.so.6: version 'GLIBC_2.35' not found" >&2
      exit 1
    fi
    echo "$name starts"
    exit 0
    ;;
esac
case $name in
  limpid)
    if [ "\${FAKE_LIMPID_EXIT:-0}" != 0 ]; then
      echo "settings.json is not valid JSON, so Limpid changed nothing in it." >&2
    fi
    exit "\${FAKE_LIMPID_EXIT:-0}"
    ;;
  limpid-core) exit "\${FAKE_CORE_EXIT:-0}" ;;
  limpid-view)
    if [ "\${FAKE_VIEW_EXIT:-0}" != 0 ]; then
      echo "limpid-view: unknown option: --install-app" >&2
      echo "usage: limpid-view" >&2
    fi
    exit "\${FAKE_VIEW_EXIT:-0}"
    ;;
esac
exit 0
EOF
  done
  if [ -n "$extra" ]; then echo surprise >"$payload/$extra"; fi
  : >"$dir/SHA256SUMS"
  for target in $TARGETS; do
    # shellcheck disable=SC2086
    tar -czf "$dir/limpid-$target.tar.gz" -C "$payload" limpid limpid-core limpid-view $extra
    printf '%s  %s\n' "$(checksum_of "$dir/limpid-$target.tar.gz")" "limpid-$target.tar.gz" >>"$dir/SHA256SUMS"
  done
  rm -rf "$payload"
}

good_release="$work/release-good"
make_release "$good_release"

# --- harness -----------------------------------------------------------------

new_case() {
  case_number=$((case_number + 1))
  case_dir="$work/case-$case_number"
  sandbox="$case_dir/sandbox"
  case_home="$sandbox/home"
  case_tmp="$sandbox/tmp"
  case_log="$sandbox/calls.log"
  gh_log="$sandbox/gh.log"
  case_out="$case_dir/stdout"
  case_err="$case_dir/stderr"
  release_dir="$good_release"
  case_path="$stubs:$tools"
  mkdir -p "$case_home" "$case_tmp"
}

# run_get [VAR=value ...] -- [get.sh arguments]; sets $status.
run_get() {
  local extra=()
  while [ $# -gt 0 ] && [ "$1" != -- ]; do
    extra+=("$1")
    shift
  done
  shift
  env -i HOME="$case_home" PATH="$case_path" TMPDIR="$case_tmp" SHELL=/bin/zsh \
    LIMPID_RELEASE_URL="file://$release_dir" LIMPID_TEST_LOG="$case_log" GH_LOG="$gh_log" \
    ${extra[@]+"${extra[@]}"} "$shell_path" "$GET" "$@" >"$case_out" 2>"$case_err" </dev/null
  status=$?
}

check() {
  local description=$1
  shift
  if "$@"; then return 0; fi
  problems+=("$description")
}

contains() { grep -qF -- "$2" "$1" 2>/dev/null; }
lacks() { ! contains "$1" "$2"; }
status_is() { [ "$status" -eq "$1" ]; }
absent() { [ ! -e "$1" ]; }
empty_dir() { [ -z "$(ls -A "$1")" ]; }
snapshot() { (cd "$sandbox" && find . | LC_ALL=C sort); }
mode_of() { ls -l "$1" | cut -c1-10; }
is_executable_755() { [ -f "$1" ] && [ "$(mode_of "$1")" = "-rwxr-xr-x" ]; }

three_installed() {
  is_executable_755 "$1/limpid" && is_executable_755 "$1/limpid-core" && is_executable_755 "$1/limpid-view"
}

only_binaries_in() {
  [ "$(ls -A "$1" | LC_ALL=C sort | tr '\n' ' ')" = "limpid limpid-core limpid-view " ]
}

issue_link() {
  grep -o "https://github.com/tjmisko/limpid/issues/new[^ ]*" "$case_err" | tail -n 1
}

decoded_issue_link() {
  local link
  link="$(issue_link)"
  printf '%b' "${link//%/\\x}"
}

has_issue_link() {
  case "$(issue_link)" in
    "$ISSUE_PREFIX"*"&body="*) return 0 ;;
  esac
  return 1
}

failed_at() { contains "$case_err" "The step that failed: $1"; }

run_test() {
  local name=$1 body=$2
  new_case
  problems=()
  "$body"
  if [ ${#problems[@]} -eq 0 ]; then
    passed=$((passed + 1))
    echo "ok - [$shell_name] $name"
    return 0
  fi
  failed=$((failed + 1))
  echo "not ok - [$shell_name] $name"
  printf '    failed check: %s\n' "${problems[@]}"
  echo "    exit status: ${status:-none}"
  sed 's/^/    stdout: /' "$case_out" 2>/dev/null
  sed 's/^/    stderr: /' "$case_err" 2>/dev/null
}

# --- tests -------------------------------------------------------------------

test_installs_three() {
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "three executables, mode 755" three_installed "$sandbox/prefix/bin"
  check "nothing else in the bin folder" only_binaries_in "$sandbox/prefix/bin"
  check "temporary folder cleaned up" empty_dir "$case_tmp"
  check "no failure reported" lacks "$case_err" "issues/new"
}

test_default_prefix() {
  run_get --
  check "exit status 0" status_is 0
  check "installed under HOME/.local/bin" three_installed "$case_home/.local/bin"
}

test_checksum_mismatch() {
  release_dir="$case_dir/release"
  cp -R "$good_release" "$release_dir"
  for target in $TARGETS; do echo tampered >>"$release_dir/limpid-$target.tar.gz"; done
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the checksum step" failed_at "verify the checksum"
  check "prints expected and found" contains "$case_err" "Expected: checksum "
  check "says nothing was installed" contains "$case_err" "Nothing was installed."
  check "prefix not created" absent "$sandbox/prefix"
  check "no binary was run" absent "$case_log"
  check "prints the issue link" has_issue_link
  check "temporary folder cleaned up" empty_dir "$case_tmp"
}

test_missing_checksum_line() {
  release_dir="$case_dir/release"
  cp -R "$good_release" "$release_dir"
  echo "0000  some-other-file.tar.gz" >"$release_dir/SHA256SUMS"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the checksum step" failed_at "verify the checksum"
  check "prefix not created" absent "$sandbox/prefix"
}

test_unsupported_os() {
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_UNAME_S=FreeBSD LIMPID_TEST_UNAME_M=x86_64 --
  check "exit status 1" status_is 1
  check "names the platform step" failed_at "detect the platform"
  check "says what was found" contains "$case_err" "operating system 'FreeBSD' on processor 'x86_64'"
  check "prints the issue link" has_issue_link
  check "link carries the OS" contains <(decoded_issue_link) "OS: FreeBSD"
  check "link carries the architecture" contains <(decoded_issue_link) "Architecture: x86_64"
  check "link carries the installer version" contains <(decoded_issue_link) "Installer: get.sh "
  check "link carries the failed step" contains <(decoded_issue_link) "Step: detect the platform"
  check "prefix not created" absent "$sandbox/prefix"
}

test_unsupported_arch() {
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=riscv64 --
  check "exit status 1" status_is 1
  check "names the platform step" failed_at "detect the platform"
  check "prints the issue link" has_issue_link
  check "prefix not created" absent "$sandbox/prefix"
}

test_target_mapping() {
  local row os machine translated expected
  for row in \
    "Darwin arm64 0 aarch64-apple-darwin" \
    "Darwin x86_64 0 x86_64-apple-darwin" \
    "Darwin x86_64 1 aarch64-apple-darwin" \
    "Linux x86_64 0 x86_64-unknown-linux-gnu" \
    "Linux amd64 0 x86_64-unknown-linux-gnu" \
    "Linux aarch64 0 aarch64-unknown-linux-gnu" \
    "Linux arm64 0 aarch64-unknown-linux-gnu"; do
    # shellcheck disable=SC2086
    set -- $row
    os=$1 machine=$2 translated=$3 expected=$4
    run_get LIMPID_TEST_UNAME_S="$os" LIMPID_TEST_UNAME_M="$machine" \
      LIMPID_TEST_PROC_TRANSLATED="$translated" -- --dry-run
    check "$os $machine (translated=$translated) exits 0" status_is 0
    check "$os $machine (translated=$translated) maps to $expected" \
      contains "$case_out" "/limpid-$expected.tar.gz"
  done
}

test_dry_run() {
  mkdir "$case_home/.claude"
  case_path="$stubs:$toolchain_stubs:$tools"
  local before
  before="$(snapshot)"
  run_get PREFIX="$sandbox/prefix" -- --dry-run
  check "exit status 0" status_is 0
  check "sandbox unchanged" [ "$before" = "$(snapshot)" ]
  check "says what it would download" contains "$case_out" "Would download file://$release_dir/limpid-"
  check "says where it would install" contains "$case_out" "into $sandbox/prefix/bin"
  check "says it would sync grammars" contains "$case_out" "Would run $sandbox/prefix/bin/limpid-core grammars sync"
  check "says it would set up Claude Code" contains "$case_out" "Would run $sandbox/prefix/bin/limpid setup claude"
  check "does not mention Codex, which is absent" lacks "$case_out" "setup codex"
  check "does not mention pi, which is absent" lacks "$case_out" "setup pi"
  check "says nothing was installed" contains "$case_out" "Dry run: nothing was installed"
}

test_unknown_flag() {
  local before
  before="$(snapshot)"
  run_get PREFIX="$sandbox/prefix" -- --frobnicate
  check "exit status 2" status_is 2
  check "names the flag" contains "$case_err" "unknown option: --frobnicate"
  check "sandbox unchanged" [ "$before" = "$(snapshot)" ]
}

test_help() {
  local before
  before="$(snapshot)"
  run_get -- --help
  check "exit status 0" status_is 0
  check "lists --dry-run" contains "$case_out" "--dry-run"
  check "lists --no-setup" contains "$case_out" "--no-setup"
  check "sandbox unchanged" [ "$before" = "$(snapshot)" ]
}

test_missing_asset() {
  release_dir="$case_dir/release"
  mkdir "$release_dir"
  cp "$good_release/SHA256SUMS" "$release_dir/SHA256SUMS"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the download step" failed_at "download the release"
  check "names the missing file" contains "$case_err" "Expected: the file limpid-"
  check "prints the issue link" has_issue_link
  check "prefix not created" absent "$sandbox/prefix"
  check "temporary folder cleaned up" empty_dir "$case_tmp"
}

test_missing_sums() {
  release_dir="$case_dir/release"
  cp -R "$good_release" "$release_dir"
  rm "$release_dir/SHA256SUMS"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the download step" failed_at "download the release"
  check "names the checksum list" contains "$case_err" "SHA256SUMS"
  check "prefix not created" absent "$sandbox/prefix"
}

test_unexpected_archive_contents() {
  release_dir="$case_dir/release"
  make_release "$release_dir" extra-file
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the unpack step" failed_at "unpack the release"
  check "says what was found" contains "$case_err" "extra-file"
  check "prefix not created" absent "$sandbox/prefix"
}

test_prefix_with_spaces() {
  local prefix="$sandbox/my prefix dir"
  mkdir "$case_home/.claude"
  case_path="$stubs:$toolchain_stubs:$tools"
  run_get PREFIX="$prefix" --
  check "exit status 0" status_is 0
  check "three executables, mode 755" three_installed "$prefix/bin"
  check "nothing else in the bin folder" only_binaries_in "$prefix/bin"
  check "ran the installed limpid-core" contains "$case_log" "limpid-core grammars sync"
  check "ran the installed limpid" contains "$case_log" "limpid setup claude"
  check "PATH line is quoted" contains "$case_err" "export PATH=\"$prefix/bin:\$PATH\""
}

without_exec() { grep -v '^Exec=' "$1"; }

same_entry_but_exec() { [ "$(without_exec "$1")" = "$(without_exec "$2")" ]; }

test_launcher_entry() {
  local share="$sandbox/my prefix/share"
  run_get LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=x86_64 PREFIX="$sandbox/my prefix" --
  check "exit status 0" status_is 0
  check "icon is assets/limpid.svg" \
    [ "$(cat "$share/icons/hicolor/scalable/apps/limpid.svg")" = "$(cat "$root/assets/limpid.svg")" ]
  check "entry is assets/limpid.desktop but for Exec" \
    same_entry_but_exec "$share/applications/limpid.desktop" "$root/assets/limpid.desktop"
  check "entry runs the installed program" \
    contains "$share/applications/limpid.desktop" "Exec=\"$sandbox/my prefix/bin/limpid\" %F"
  check "no temporary files left" [ "$(ls -A "$share/applications")" = limpid.desktop ]
}

test_launcher_data_home() {
  run_get LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=x86_64 XDG_DATA_HOME="$sandbox/data" --
  check "exit status 0" status_is 0
  check "entry under XDG_DATA_HOME" contains "$sandbox/data/applications/limpid.desktop" "Name=Limpid"
  check "nothing under HOME/.local/share" absent "$case_home/.local/share"
}

test_launcher_keeps_own_entry() {
  local entry="$sandbox/prefix/share/applications/limpid.desktop"
  mkdir -p "$sandbox/prefix/share/applications"
  printf '[Desktop Entry]\nName=mine\n' >"$entry"
  run_get LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=x86_64 PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "entry untouched" [ "$(cat "$entry")" = "$(printf '[Desktop Entry]\nName=mine')" ]
  check "says so" contains "$case_out" "Kept your own launcher entry"
}

test_launcher_updates_its_entry() {
  local entry="$sandbox/prefix/share/applications/limpid.desktop"
  mkdir -p "$sandbox/prefix/share/applications"
  printf 'Name=stale\nX-Limpid-Installer=true\n' >"$entry"
  run_get LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=x86_64 PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "stale entry replaced" lacks "$entry" "stale"
  check "entry written" contains "$entry" "Name=Limpid"
}

test_launcher_cannot_write() {
  mkdir -p "$sandbox/prefix"
  echo "not a folder" >"$sandbox/prefix/share"
  run_get LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=x86_64 PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "programs installed" three_installed "$sandbox/prefix/bin"
  check "warns" contains "$case_err" "Limpid is not in your application launcher"
  check "no issue link" lacks "$case_err" "issues/new"
}

test_launcher_odd_prefix() {
  run_get LIMPID_TEST_UNAME_S=Linux LIMPID_TEST_UNAME_M=x86_64 PREFIX="$sandbox/100%" --
  check "exit status 0" status_is 0
  check "no entry" absent "$sandbox/100%/share/applications/limpid.desktop"
  check "warns" contains "$case_err" "a launcher entry cannot hold"
}

test_app_on_macos() {
  run_get LIMPID_TEST_UNAME_S=Darwin LIMPID_TEST_UNAME_M=arm64 PREFIX="$sandbox/my prefix" --
  check "exit status 0" status_is 0
  check "the viewer writes the app" \
    contains "$case_log" "limpid-view --install-app $sandbox/my prefix/Applications"
  check "says so" contains "$case_out" "Added Limpid to your applications"
  check "no Linux launcher entry" absent "$sandbox/my prefix/share"
}

test_app_in_home() {
  run_get LIMPID_TEST_UNAME_S=Darwin LIMPID_TEST_UNAME_M=arm64 --
  check "exit status 0" status_is 0
  check "the app goes in ~/Applications" \
    contains "$case_log" "limpid-view --install-app $case_home/Applications"
}

test_app_not_written() {
  run_get LIMPID_TEST_UNAME_S=Darwin LIMPID_TEST_UNAME_M=arm64 FAKE_VIEW_EXIT=1 \
    PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "programs installed" three_installed "$sandbox/prefix/bin"
  check "warns" contains "$case_err" "Limpid is not in your applications"
  check "says why" contains "$case_err" "unknown option: --install-app"
  check "no issue link" lacks "$case_err" "issues/new"
}

test_rerun() {
  local prefix="$sandbox/prefix"
  run_get PREFIX="$prefix" --
  check "first run exits 0" status_is 0
  echo "stale" >"$prefix/bin/limpid"
  chmod 600 "$prefix/bin/limpid"
  run_get PREFIX="$prefix" --
  check "second run exits 0" status_is 0
  check "three executables, mode 755" three_installed "$prefix/bin"
  check "stale binary replaced" lacks "$prefix/bin/limpid" "stale"
  check "no staging folder left behind" only_binaries_in "$prefix/bin"
}

test_issue_link_has_no_home() {
  echo "not a folder" >"$case_home/blocked"
  run_get PREFIX="$case_home/blocked" --
  check "exit status 1" status_is 1
  check "names the install step" failed_at "install the programs"
  check "terminal message names the real folder" contains "$case_err" "$case_home/blocked/bin"
  check "prints the issue link" has_issue_link
  check "link has no home directory" lacks <(decoded_issue_link) "$case_home"
  check "link has no encoded home directory" lacks <(issue_link) "${case_home//\//%2F}"
  check "link shows the folder under ~" contains <(decoded_issue_link) "~/blocked/bin"
}

test_setup_runs_with_claude_dir() {
  mkdir "$case_home/.claude"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "ran limpid setup claude" contains "$case_log" "limpid setup claude"
  check "reports the outcome" contains "$case_out" "Claude Code plugin registered"
  check "claude folder untouched" empty_dir "$case_home/.claude"
}

test_setup_runs_with_claude_on_path() {
  case_path="$stubs:$claude_stubs:$tools"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "ran limpid setup claude" contains "$case_log" "limpid setup claude"
}

test_setup_runs_for_codex_and_pi() {
  mkdir "$case_home/.codex" "$case_home/.pi"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "ran limpid setup codex" contains "$case_log" "limpid setup codex"
  check "ran limpid setup pi" contains "$case_log" "limpid setup pi"
  check "did not run limpid setup claude" lacks "$case_log" "setup claude"
  check "says it is connecting Codex" contains "$case_out" "Connecting Limpid to Codex"
  check "says it is connecting pi" contains "$case_out" "Connecting Limpid to pi"
  check "codex folder untouched" empty_dir "$case_home/.codex"
  check "pi folder untouched" empty_dir "$case_home/.pi"
}

test_setup_runs_with_codex_home_and_pi_dir() {
  mkdir "$sandbox/codex home" "$sandbox/pi dir"
  run_get PREFIX="$sandbox/prefix" CODEX_HOME="$sandbox/codex home" \
    PI_CODING_AGENT_DIR="$sandbox/pi dir" --
  check "exit status 0" status_is 0
  check "ran limpid setup codex" contains "$case_log" "limpid setup codex"
  check "ran limpid setup pi" contains "$case_log" "limpid setup pi"
}

test_dry_run_lists_codex_and_pi() {
  mkdir "$case_home/.codex" "$case_home/.pi"
  local before
  before="$(snapshot)"
  run_get PREFIX="$sandbox/prefix" -- --dry-run
  check "exit status 0" status_is 0
  check "sandbox unchanged" [ "$before" = "$(snapshot)" ]
  check "says it would set up Codex" contains "$case_out" "Would run $sandbox/prefix/bin/limpid setup codex"
  check "says it would set up pi" contains "$case_out" "Would run $sandbox/prefix/bin/limpid setup pi"
  run_get PREFIX="$sandbox/prefix" -- --dry-run --no-setup
  check "leaves Codex out with --no-setup" lacks "$case_out" "setup codex"
  check "leaves pi out with --no-setup" lacks "$case_out" "setup pi"
}

test_other_setup_declined() {
  mkdir "$case_home/.codex"
  run_get PREFIX="$sandbox/prefix" FAKE_LIMPID_EXIT=1 --
  check "exit status 0" status_is 0
  check "three executables installed" three_installed "$sandbox/prefix/bin"
  check "says it is installed but not connected" contains "$case_err" \
    "Limpid is installed, but it is not connected to Codex yet."
  check "says how to try again" contains "$case_err" "$sandbox/prefix/bin/limpid setup codex"
  check "no failure reported" lacks "$case_err" "The step that failed"
  check "no issue link" lacks "$case_err" "issues/new"
}

test_no_setup_flag() {
  mkdir "$case_home/.claude" "$case_home/.codex" "$case_home/.pi"
  run_get PREFIX="$sandbox/prefix" -- --no-setup
  check "exit status 0" status_is 0
  check "three executables installed" three_installed "$sandbox/prefix/bin"
  check "did not run limpid setup claude" lacks "$case_log" "setup claude"
  check "did not run limpid setup codex" lacks "$case_log" "setup codex"
  check "did not run limpid setup pi" lacks "$case_log" "setup pi"
  check "says it was skipped" contains "$case_out" "--no-setup"
}

test_setup_skipped_without_claude() {
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "did not run limpid setup claude" lacks "$case_log" "setup claude"
  check "did not run limpid setup codex" lacks "$case_log" "setup codex"
  check "did not run limpid setup pi" lacks "$case_log" "setup pi"
  check "says Claude Code was not found" contains "$case_out" "Claude Code was not found"
  check "tells how to register later" contains "$case_out" "limpid setup claude"
}

test_setup_declined() {
  mkdir "$case_home/.claude"
  printf 'y\n' >"$case_dir/tty"
  run_get PREFIX="$sandbox/prefix" FAKE_LIMPID_EXIT=1 \
    LIMPID_TEST_TTY="$case_dir/tty" FAKE_GH_AUTH=0 --
  check "exit status 0" status_is 0
  check "three executables installed" three_installed "$sandbox/prefix/bin"
  check "prints what setup said" contains "$case_out" "settings.json is not valid JSON"
  check "says it is installed but not connected" contains "$case_err" \
    "Limpid is installed, but it is not connected to Claude Code yet."
  check "does not claim the plugin is registered" lacks "$case_out" "Claude Code plugin registered"
  check "no failure reported" lacks "$case_err" "The step that failed"
  check "no issue link" lacks "$case_err" "issues/new"
  check "no offer to file an issue" lacks "$case_err" "[y/N]"
  check "gh not called" absent "$gh_log"
  check "still prints the PATH hint" contains "$case_err" "is not on your PATH"
  check "next steps start with connecting" contains "$case_out" \
    "1. Connect Limpid to Claude Code: follow the message above, or run: $sandbox/prefix/bin/limpid setup claude"
  check "next steps end with /read" contains <(tail -n 1 "$case_out") "type /read"
  check "temporary folder cleaned up" empty_dir "$case_tmp"
}

test_setup_runs_with_claude_config_dir() {
  mkdir "$sandbox/claude config"
  run_get PREFIX="$sandbox/prefix" CLAUDE_CONFIG_DIR="$sandbox/claude config" --
  check "exit status 0" status_is 0
  check "ran limpid setup claude" contains "$case_log" "limpid setup claude"
  check "home has no .claude folder" absent "$case_home/.claude"
}

test_setup_skipped_when_claude_config_dir_is_missing() {
  run_get PREFIX="$sandbox/prefix" CLAUDE_CONFIG_DIR="$sandbox/no-such-folder" --
  check "exit status 0" status_is 0
  check "did not run limpid setup claude" lacks "$case_log" "setup claude"
}

cannot_start() {
  mkdir "$case_home/.claude"
  case_path="$stubs:$toolchain_stubs:$tools"
  run_get PREFIX="$sandbox/prefix" FAKE_CANNOT_START="$1" --
  check "exit status 1" status_is 1
  check "names the start step" failed_at "start the installed programs"
  check "says which program" contains "$case_err" "Expected: $1 to start"
  check "says the build does not run here" contains "$case_err" \
    "this build of Limpid does not run on this system"
  check "says to build from source" contains "$case_err" "build from source"
  check "shows what the program said" contains "$case_err" "GLIBC_2.35"
  check "says the programs are in place" contains "$case_err" "The three programs are in $sandbox/prefix/bin"
  check "did not go on to grammars sync" lacks "$case_log" "grammars sync"
  check "did not go on to setup" lacks "$case_log" "setup claude"
  check "temporary folder cleaned up" empty_dir "$case_tmp"
}

test_limpid_cannot_start() { cannot_start limpid; }
test_core_cannot_start() { cannot_start limpid-core; }

test_binaries_started() {
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "started limpid" contains "$case_log" "limpid --help"
  check "started limpid-core" contains "$case_log" "limpid-core instructions"
  check "their output is not shown" lacks "$case_out" "starts"
}

test_tar_warnings_ignored() {
  case_path="$stubs:$noisy_tar_stubs:$tools"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "three executables, mode 755" three_installed "$sandbox/prefix/bin"
}

test_unreadable_archive() {
  release_dir="$case_dir/release"
  mkdir "$release_dir"
  : >"$release_dir/SHA256SUMS"
  for target in $TARGETS; do
    echo "not an archive" >"$release_dir/limpid-$target.tar.gz"
    printf '%s  %s\n' "$(checksum_of "$release_dir/limpid-$target.tar.gz")" "limpid-$target.tar.gz" >>"$release_dir/SHA256SUMS"
  done
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the unpack step" failed_at "unpack the release"
  check "says what was expected" contains "$case_err" "Expected: a readable .tar.gz archive"
  # BSD tar reports on the "Found:" line itself; GNU tar leads with gzip's line.
  check "shows what tar said" contains "$case_err" "tar: "
  check "prefix not created" absent "$sandbox/prefix"
  check "temporary folder cleaned up" empty_dir "$case_tmp"
}

test_root_in_another_home() {
  mkdir "$case_home/.claude"
  printf 'y\n' >"$case_dir/tty"
  local before
  before="$(snapshot)"
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_UID=0 LIMPID_TEST_ROOT_HOME="$sandbox/root-home" \
    LIMPID_TEST_TTY="$case_dir/tty" FAKE_GH_AUTH=0 --
  check "exit status 1" status_is 1
  check "says it is running as root" contains "$case_err" "running as root"
  check "names the home folder" contains "$case_err" "HOME is $case_home"
  check "says to run without sudo" contains "$case_err" "without sudo"
  check "no issue link" lacks "$case_err" "issues/new"
  check "gh not called" absent "$gh_log"
  check "sandbox unchanged" [ "$before" = "$(snapshot)" ]
}

test_root_in_its_own_home() {
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_UID=0 LIMPID_TEST_ROOT_HOME="$case_home" --
  check "exit status 0" status_is 0
  check "three executables installed" three_installed "$sandbox/prefix/bin"
}

test_issue_link_has_no_custom_url() {
  release_dir="$case_dir/release"
  mkdir "$release_dir"
  cp "$good_release/SHA256SUMS" "$release_dir/SHA256SUMS"
  printf 'y\n' >"$case_dir/tty"
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_TTY="$case_dir/tty" FAKE_GH_AUTH=0 --
  check "exit status 1" status_is 1
  check "names the download step" failed_at "download the release"
  check "terminal message names the real address" contains "$case_err" "file://$release_dir/limpid-"
  check "prints the issue link" has_issue_link
  check "link has no download address" lacks <(decoded_issue_link) "$release_dir"
  check "link has no encoded download address" lacks <(issue_link) "${release_dir//\//%2F}"
  check "link says the address was custom" contains <(decoded_issue_link) "<custom url>/limpid-"
  check "called gh issue create" contains "$gh_log" "gh issue create"
  check "issue text has no download address" lacks "$gh_log" "$release_dir"
}

test_issue_link_has_no_custom_host() {
  # Nothing listens on port 9 of this machine, so curl fails naming the host.
  run_get PREFIX="$sandbox/prefix" LIMPID_RELEASE_URL="http://someone@127.0.0.1:9/private/releases/" --
  check "exit status 1" status_is 1
  check "names the download step" failed_at "download the release"
  check "terminal message names the host" contains "$case_err" "127.0.0.1"
  check "prints the issue link" has_issue_link
  check "link has no host" lacks <(decoded_issue_link) "127.0.0.1"
  check "link has no path" lacks <(decoded_issue_link) "private/releases"
  check "link says the address was custom" contains <(decoded_issue_link) "<custom url>"
}

test_issue_link_has_no_prefix() {
  echo "not a folder" >"$sandbox/blocked"
  printf 'y\n' >"$case_dir/tty"
  run_get PREFIX="$sandbox/blocked/" LIMPID_TEST_TTY="$case_dir/tty" FAKE_GH_AUTH=0 --
  check "exit status 1" status_is 1
  check "names the install step" failed_at "install the programs"
  check "terminal message names the real folder" contains "$case_err" "$sandbox/blocked/bin"
  check "prints the issue link" has_issue_link
  check "link has no prefix" lacks <(decoded_issue_link) "$sandbox/blocked"
  check "link has no encoded prefix" lacks <(issue_link) "${sandbox//\//%2F}%2Fblocked"
  check "link shows the folder under \$PREFIX" contains <(decoded_issue_link) '$PREFIX/bin'
  check "called gh issue create" contains "$gh_log" "gh issue create"
  check "issue text has no prefix" lacks "$gh_log" "$sandbox/blocked"
}

test_grammars_skipped_without_toolchain() {
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "did not run grammars sync" lacks "$case_log" "grammars sync"
  check "says eight languages are built in" contains "$case_out" "Eight languages are built in"
  check "names the command for later" contains "$case_out" "limpid-core grammars sync"
}

test_grammars_run_with_toolchain() {
  case_path="$stubs:$toolchain_stubs:$tools"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "ran grammars sync" contains "$case_log" "limpid-core grammars sync"
}

test_grammars_failure_is_warning() {
  case_path="$stubs:$toolchain_stubs:$tools"
  run_get PREFIX="$sandbox/prefix" FAKE_CORE_EXIT=1 --
  check "exit status 0" status_is 0
  check "warns" contains "$case_err" "Warning: limpid-core grammars sync did not finish"
  check "no failure reported" lacks "$case_err" "issues/new"
  check "three executables installed" three_installed "$sandbox/prefix/bin"
}

test_path_warning_zsh() {
  run_get --
  check "exit status 0" status_is 0
  check "warns" contains "$case_err" "is not on your PATH"
  check "names the profile file" contains "$case_err" "~/.zshrc"
  check "prints the exact line" contains "$case_err" '  export PATH="$HOME/.local/bin:$PATH"'
}

test_path_warning_fish() {
  run_get SHELL=/usr/bin/fish --
  check "exit status 0" status_is 0
  check "names the fish config" contains "$case_err" "~/.config/fish/config.fish"
  check "prints the exact line" contains "$case_err" '  fish_add_path "$HOME/.local/bin"'
}

test_no_path_warning() {
  run_get PATH="$case_path:$case_home/.local/bin" --
  check "exit status 0" status_is 0
  check "no warning" lacks "$case_err" "is not on your PATH"
}

test_next_steps() {
  mkdir "$case_home/.claude"
  run_get PREFIX="$sandbox/prefix" --
  check "exit status 0" status_is 0
  check "first of the last three lines: restart" contains <(tail -n 3 "$case_out" | sed -n 1p) "1. Restart Claude Code"
  check "second of the last three lines: /read" contains <(tail -n 3 "$case_out" | sed -n 2p) "type /read"
  check "third line is the third step" contains <(tail -n 1 "$case_out") "3. "
}

test_version_pin() {
  env -i HOME="$case_home" PATH="$case_path" TMPDIR="$case_tmp" LIMPID_VERSION=v0.1.0 \
    "$shell_path" "$GET" --dry-run >"$case_out" 2>"$case_err" </dev/null
  status=$?
  check "exit status 0" status_is 0
  check "uses the tag's download URL" contains "$case_out" \
    "https://github.com/tjmisko/limpid/releases/download/v0.1.0/limpid-"
}

test_latest_url() {
  env -i HOME="$case_home" PATH="$case_path" TMPDIR="$case_tmp" \
    "$shell_path" "$GET" --dry-run >"$case_out" 2>"$case_err" </dev/null
  status=$?
  check "exit status 0" status_is 0
  check "uses the latest download URL" contains "$case_out" \
    "https://github.com/tjmisko/limpid/releases/latest/download/limpid-"
  check "names the checksum list" contains "$case_out" \
    "https://github.com/tjmisko/limpid/releases/latest/download/SHA256SUMS"
}

test_bad_version() {
  run_get LIMPID_VERSION="../evil" PREFIX="$sandbox/prefix" --
  check "exit status 1" status_is 1
  check "names the release step" failed_at "choose the release"
  check "prefix not created" absent "$sandbox/prefix"
}

test_piped() {
  env -i HOME="$case_home" PATH="$case_path" TMPDIR="$case_tmp" SHELL=/bin/zsh \
    PREFIX="$sandbox/prefix" LIMPID_RELEASE_URL="file://$release_dir" \
    LIMPID_TEST_LOG="$case_log" GH_LOG="$gh_log" \
    "$shell_path" -s -- --no-setup <"$GET" >"$case_out" 2>"$case_err"
  status=$?
  check "exit status 0" status_is 0
  check "three executables, mode 755" three_installed "$sandbox/prefix/bin"
  check "honoured --no-setup" contains "$case_out" "--no-setup"
}

test_truncated_script() {
  local lines
  lines=$(($(wc -l <"$GET") - 1))
  head -n "$lines" "$GET" >"$case_dir/truncated.sh"
  local before
  before="$(snapshot)"
  env -i HOME="$case_home" PATH="$case_path" TMPDIR="$case_tmp" PREFIX="$sandbox/prefix" \
    LIMPID_RELEASE_URL="file://$release_dir" \
    "$shell_path" -s <"$case_dir/truncated.sh" >"$case_out" 2>"$case_err"
  status=$?
  check "sandbox unchanged" [ "$before" = "$(snapshot)" ]
  check "printed nothing" [ ! -s "$case_out" ]
}

# The issue prompt: gh is a stub, and LIMPID_TEST_TTY stands in for /dev/tty.
failing_run_with_tty() {
  local answer=$1 auth=$2
  printf '%s' "$answer" >"$case_dir/tty"
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_UNAME_S=FreeBSD LIMPID_TEST_UNAME_M=x86_64 \
    LIMPID_TEST_TTY="$case_dir/tty" FAKE_GH_AUTH="$auth" --
}

test_issue_not_filed_on_empty_answer() {
  failing_run_with_tty $'\n' 0
  check "exit status 1" status_is 1
  check "asked" contains "$case_err" "[y/N]"
  check "gh issue create not called" lacks "$gh_log" "issue create"
  check "says so" contains "$case_err" "No issue was filed."
}

test_issue_not_filed_on_no() {
  failing_run_with_tty $'n\n' 0
  check "gh issue create not called" lacks "$gh_log" "issue create"
}

test_issue_not_filed_on_other_answer() {
  failing_run_with_tty $'maybe yes\n' 0
  check "gh issue create not called" lacks "$gh_log" "issue create"
}

test_issue_not_filed_without_terminal() {
  run_get PREFIX="$sandbox/prefix" LIMPID_TEST_UNAME_S=FreeBSD LIMPID_TEST_UNAME_M=x86_64 \
    LIMPID_TEST_TTY="$case_dir/no-such-terminal" FAKE_GH_AUTH=0 --
  check "exit status 1" status_is 1
  check "did not ask" lacks "$case_err" "[y/N]"
  check "gh issue create not called" lacks "$gh_log" "issue create"
  check "still prints the issue link" has_issue_link
}

test_issue_not_offered_when_gh_logged_out() {
  failing_run_with_tty $'y\n' 1
  check "exit status 1" status_is 1
  check "did not ask" lacks "$case_err" "[y/N]"
  check "gh issue create not called" lacks "$gh_log" "issue create"
}

test_issue_filed_on_yes() {
  echo "not a folder" >"$case_home/blocked"
  printf 'y\n' >"$case_dir/tty"
  run_get PREFIX="$case_home/blocked" LIMPID_TEST_TTY="$case_dir/tty" FAKE_GH_AUTH=0 --
  check "exit status 1" status_is 1
  check "called gh issue create for the repository" contains "$gh_log" "gh issue create --repo tjmisko/limpid --title"
  check "reports the new issue" contains "$case_err" "Filed: https://github.com/tjmisko/limpid/issues/999"
  check "issue text has no home directory" lacks "$gh_log" "$case_home"
  check "issue text shows the folder under ~" contains "$gh_log" "~/blocked/bin"
}

# --- run ---------------------------------------------------------------------

run_all() {
  run_test "should install three executables into PREFIX/bin when the release is valid" test_installs_three
  run_test "should install into HOME/.local/bin when PREFIX is not set" test_default_prefix
  run_test "should refuse and install nothing when the checksum does not match" test_checksum_mismatch
  run_test "should refuse and install nothing when SHA256SUMS has no line for the asset" test_missing_checksum_line
  run_test "should fail with the issue link when the operating system is unsupported" test_unsupported_os
  run_test "should fail with the issue link when the processor is unsupported" test_unsupported_arch
  run_test "should pick the matching release target when the platform is supported, preferring arm64 under Rosetta" test_target_mapping
  run_test "should change nothing when --dry-run is given" test_dry_run
  run_test "should exit 2 and change nothing when a flag is unknown" test_unknown_flag
  run_test "should print usage and change nothing when --help is given" test_help
  run_test "should fail naming the download step when the release asset is missing" test_missing_asset
  run_test "should fail naming the download step when SHA256SUMS is missing" test_missing_sums
  run_test "should refuse and install nothing when the archive holds an unexpected file" test_unexpected_archive_contents
  run_test "should install and run the binaries when PREFIX contains spaces" test_prefix_with_spaces
  run_test "should succeed and replace the binaries when run again over an existing install" test_rerun
  run_test "should keep the home directory out of the issue link when the failure mentions it" test_issue_link_has_no_home
  run_test "should run limpid setup claude when ~/.claude exists" test_setup_runs_with_claude_dir
  run_test "should run limpid setup claude when claude is on PATH" test_setup_runs_with_claude_on_path
  run_test "should run limpid setup codex and pi when their folders exist" test_setup_runs_for_codex_and_pi
  run_test "should run limpid setup codex and pi when CODEX_HOME and PI_CODING_AGENT_DIR name folders" test_setup_runs_with_codex_home_and_pi_dir
  run_test "should list the Codex and pi setup when --dry-run finds them" test_dry_run_lists_codex_and_pi
  run_test "should finish with exit 0 and no issue link when limpid setup codex declines" test_other_setup_declined
  run_test "should not run any setup when --no-setup is given" test_no_setup_flag
  run_test "should not run limpid setup claude when Claude Code is absent" test_setup_skipped_without_claude
  run_test "should finish with exit 0 and no issue link when limpid setup claude declines" test_setup_declined
  run_test "should run limpid setup claude when CLAUDE_CONFIG_DIR names a folder" test_setup_runs_with_claude_config_dir
  run_test "should not run limpid setup claude when CLAUDE_CONFIG_DIR names no folder and Claude Code is absent" test_setup_skipped_when_claude_config_dir_is_missing
  run_test "should fail saying the build does not run here when limpid cannot start" test_limpid_cannot_start
  run_test "should fail saying the build does not run here when limpid-core cannot start" test_core_cannot_start
  run_test "should start limpid and limpid-core when they are installed" test_binaries_started
  run_test "should add the launcher entry and icon from assets/ when installing on Linux" test_launcher_entry
  run_test "should put the launcher entry under XDG_DATA_HOME when it is set and PREFIX is not" test_launcher_data_home
  run_test "should keep a launcher entry when the installer did not write it" test_launcher_keeps_own_entry
  run_test "should replace the launcher entry when the installer wrote it" test_launcher_updates_its_entry
  run_test "should finish with a warning when the launcher entry cannot be written" test_launcher_cannot_write
  run_test "should skip the launcher entry when PREFIX has a character Exec cannot hold" test_launcher_odd_prefix
  run_test "should add Limpid.app and no launcher entry when installing on macOS" test_app_on_macos
  run_test "should put Limpid.app in the home folder when PREFIX is not set" test_app_in_home
  run_test "should finish with a warning when Limpid.app cannot be written" test_app_not_written
  run_test "should install when tar prints warnings while listing the archive" test_tar_warnings_ignored
  run_test "should fail naming the unpack step when the download is not an archive" test_unreadable_archive
  run_test "should refuse without an issue link when run as root in another user's home" test_root_in_another_home
  run_test "should install when run as root in root's own home" test_root_in_its_own_home
  run_test "should keep a custom download address out of the issue when the failure mentions it" test_issue_link_has_no_custom_url
  run_test "should keep the host of a custom download address out of the issue when curl names it" test_issue_link_has_no_custom_host
  run_test "should keep a PREFIX outside the home directory out of the issue when the failure mentions it" test_issue_link_has_no_prefix
  run_test "should skip grammars sync and say eight languages are built in when cc and git are absent" test_grammars_skipped_without_toolchain
  run_test "should run limpid-core grammars sync when cc and git are present" test_grammars_run_with_toolchain
  run_test "should warn and still succeed when grammars sync fails" test_grammars_failure_is_warning
  run_test "should print the exact zsh PATH line when the bin folder is not on PATH" test_path_warning_zsh
  run_test "should print the fish PATH line when the shell is fish" test_path_warning_fish
  run_test "should not warn about PATH when the bin folder is on PATH" test_no_path_warning
  run_test "should end with three next-step lines when the plugin is registered" test_next_steps
  run_test "should download from the tag when LIMPID_VERSION is set" test_version_pin
  run_test "should download from the latest release when nothing is overridden" test_latest_url
  run_test "should refuse when LIMPID_VERSION is not a tag name" test_bad_version
  run_test "should install when the script is piped to the shell on stdin" test_piped
  run_test "should do nothing when the piped script is cut off before its last line" test_truncated_script
  run_test "should not file an issue when the answer is empty" test_issue_not_filed_on_empty_answer
  run_test "should not file an issue when the answer is no" test_issue_not_filed_on_no
  run_test "should not file an issue when the answer is anything but yes" test_issue_not_filed_on_other_answer
  run_test "should not ask or file an issue when no terminal is available" test_issue_not_filed_without_terminal
  run_test "should not ask or file an issue when gh is not logged in" test_issue_not_offered_when_gh_logged_out
  run_test "should file the issue with gh, without the home directory, when the answer is yes" test_issue_filed_on_yes
}

shells_run=0
for shell_name in sh dash; do
  shell_path="$(command -v "$shell_name" 2>/dev/null)" || continue
  shells_run=$((shells_run + 1))
  run_all
done

echo
echo "$passed passed, $failed failed, across $shells_run shell(s)"
[ "$failed" -eq 0 ] && [ "$shells_run" -gt 0 ]
