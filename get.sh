#!/bin/sh
# Install a prebuilt Limpid release into ${PREFIX:-$HOME/.local}/bin.
#
#   curl -fsSL https://raw.githubusercontent.com/tjmisko/limpid/main/get.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/tjmisko/limpid/main/get.sh | sh -s -- --dry-run
#
# POSIX sh only: this runs as `curl ... | sh`. Everything lives in functions
# and `main` is called on the last line, so a truncated download runs nothing.
# To build from source instead, clone the repository and run ./install.sh.

set -u

INSTALLER_VERSION=1
REPO=tjmisko/limpid
BINARIES='limpid limpid-core limpid-view'

usage() {
  cat <<'EOF'
Install Limpid: the binaries limpid, limpid-core and limpid-view.

  curl -fsSL https://raw.githubusercontent.com/tjmisko/limpid/main/get.sh | sh
  curl -fsSL https://raw.githubusercontent.com/tjmisko/limpid/main/get.sh | sh -s -- [options]

Options:
  --dry-run    print what would happen, change nothing
  --no-setup   do not connect Limpid to Claude Code, Codex or pi
  --help       show this help

Environment:
  PREFIX               install into $PREFIX/bin (default: $HOME/.local)
  LIMPID_VERSION       install this release tag, such as v0.1.0 (default: latest)
  LIMPID_RELEASE_URL   download the release files from this base URL instead
EOF
}

say() {
  printf '%s\n' "$*"
}

warn() {
  printf '%s\n' "$*" >&2
}

# --- failure reporting -------------------------------------------------------

# Percent-encode $1 for use in a URL query value.
urlencode() {
  printf '%s' "$1" | LC_ALL=C od -An -v -tx1 | LC_ALL=C awk '
    BEGIN { for (i = 0; i < 256; i++) code[sprintf("%02x", i)] = i }
    {
      for (f = 1; f <= NF; f++) {
        n = code[$f]
        if ((n >= 48 && n <= 57) || (n >= 65 && n <= 90) || (n >= 97 && n <= 122) ||
            n == 45 || n == 46 || n == 95 || n == 126)
          printf "%c", n
        else
          printf "%%%s", toupper($f)
      }
    }'
}

# Filter stdin: the home directory becomes ~, and a custom download location,
# a PREFIX outside the home directory, and the user and host names are
# replaced, so nothing personal ends up in a public issue.
scrub() {
  LIMPID_SCRUB_URL=$custom_url \
  LIMPID_SCRUB_URL_REST=$custom_url_rest \
  LIMPID_SCRUB_PREFIX=$custom_prefix \
  LIMPID_SCRUB_HOME=$home_dir \
  LIMPID_SCRUB_HOME_REAL=$home_real \
  LIMPID_SCRUB_USER=$user_name \
  LIMPID_SCRUB_HOST=$host_name \
  LIMPID_SCRUB_HOST_SHORT=${host_name%%.*} \
  LC_ALL=C awk '
    function literal(text, needle, with,    out, at) {
      if (length(needle) < 2) return text
      out = ""
      while ((at = index(text, needle)) > 0) {
        out = out substr(text, 1, at - 1) with
        text = substr(text, at + length(needle))
      }
      return out text
    }
    # Replace needle only where it stands alone, not inside a longer word.
    function token(text, needle, with,    out, at, before, after, size) {
      size = length(needle)
      if (size == 0) return text
      out = ""
      while ((at = index(text, needle)) > 0) {
        before = (at > 1) ? substr(text, at - 1, 1) : substr(out, length(out), 1)
        after = substr(text, at + size, 1)
        if (before ~ /[A-Za-z0-9_]/ || after ~ /[A-Za-z0-9_]/) {
          out = out substr(text, 1, at)
          text = substr(text, at + 1)
          continue
        }
        out = out substr(text, 1, at - 1) with
        text = substr(text, at + size)
      }
      return out text
    }
    {
      line = $0
      line = literal(line, ENVIRON["LIMPID_SCRUB_URL"], "<custom url>")
      line = literal(line, ENVIRON["LIMPID_SCRUB_URL_REST"], "<custom url>")
      line = literal(line, ENVIRON["LIMPID_SCRUB_HOME"], "~")
      line = literal(line, ENVIRON["LIMPID_SCRUB_HOME_REAL"], "~")
      # After the home directory, so a PREFIX inside it still reads ~/...
      line = literal(line, ENVIRON["LIMPID_SCRUB_PREFIX"], "$PREFIX")
      line = token(line, ENVIRON["LIMPID_SCRUB_HOST"], "<host>")
      line = token(line, ENVIRON["LIMPID_SCRUB_HOST_SHORT"], "<host>")
      line = token(line, ENVIRON["LIMPID_SCRUB_USER"], "<user>")
      print line
    }'
}

# Ask on the terminal whether to file the issue with gh. Files nothing unless
# the answer is an explicit yes.
offer_to_file() {
  command -v gh >/dev/null 2>&1 || return 0
  tty_path=${LIMPID_TEST_TTY:-/dev/tty}
  ( : <"$tty_path" ) 2>/dev/null || return 0
  gh auth status >/dev/null 2>&1 || return 0

  question="File this issue now with the GitHub CLI (gh) as a public issue on $REPO? [y/N] "
  if [ -n "${LIMPID_TEST_TTY:-}" ]; then
    printf '%s' "$question" >&2
  else
    printf '%s' "$question" >/dev/tty
  fi
  answer=
  IFS= read -r answer <"$tty_path" || :
  case $answer in
    y | Y | yes | Yes | YES) ;;
    *)
      warn "No issue was filed."
      return 0
      ;;
  esac

  if issue_output=$(gh issue create --repo "$REPO" --title "$1" --body "$2" 2>&1); then
    warn "Filed: $issue_output"
  else
    warn "gh could not file the issue. The link above still works."
    warn "$issue_output"
  fi
}

# report_failure STEP EXPECTED FOUND
report_failure() {
  failure_reported=1
  failed_step=$1
  failed_expected=$2
  failed_found=$(printf '%s\n' "$3" | tail -n 6 | cut -c1-400)

  warn ""
  warn "Limpid was not installed correctly. The step that failed: $failed_step"
  warn ""
  warn "  Expected: $failed_expected"
  warn "  Found:    $failed_found"
  warn ""
  if [ "$binaries_installed" = 1 ]; then
    warn "The three programs are in $bin_dir, but this step did not finish."
  else
    warn "Nothing was installed."
  fi

  issue_title=$(printf '%s\n' "get.sh failed: $failed_step (${target:-$os $machine})" | scrub)
  issue_body=$(scrub <<EOF
The Limpid installer (get.sh) stopped.

Step: $failed_step
Expected: $failed_expected
Found: $failed_found

OS: $os $os_release
Architecture: $machine${arch_note}
Target: ${target:-none (unsupported platform)}
Installer: get.sh $INSTALLER_VERSION
Release: $release_label
EOF
)
  issue_link="https://github.com/$REPO/issues/new?title=$(urlencode "$issue_title")&body=$(urlencode "$issue_body")"

  warn ""
  warn "To report this, open the link below. It is filled in already and holds"
  warn "no personal paths, download address, user name or computer name:"
  warn ""
  warn "  $issue_link"
  warn ""
  offer_to_file "$issue_title" "$issue_body"
}

fail() {
  report_failure "$1" "$2" "$3"
  exit 1
}

cleanup() {
  if [ -n "$tmp_dir" ]; then rm -rf "$tmp_dir"; fi
  if [ -n "$stage_dir" ]; then rm -rf "$stage_dir"; fi
}

on_exit() {
  exit_status=$1
  trap - EXIT
  if [ "$exit_status" -ne 0 ] && [ "$failure_reported" = 0 ]; then
    report_failure "$step" "this step to finish" \
      "the installer stopped unexpectedly with exit status $exit_status"
  fi
  cleanup
  exit "$exit_status"
}

on_signal() {
  failure_reported=1
  warn ""
  warn "Cancelled."
  exit 130
}

# --- steps -------------------------------------------------------------------

# Under `sudo` with HOME kept, everything installed and every file setup
# writes in ~/.claude would belong to root inside another user's home.
refuse_root_in_another_home() {
  [ "${LIMPID_TEST_UID:-$(id -u 2>/dev/null)}" = 0 ] || return 0
  [ -n "$home_dir" ] || return 0
  root_home=~root
  if [ -n "${LIMPID_TEST_ROOT_HOME:-}" ]; then root_home=$LIMPID_TEST_ROOT_HOME; fi
  root_real=$(cd "$root_home" 2>/dev/null && pwd -P) || root_real=$root_home
  if [ "$home_dir" = "$root_home" ] || [ "${home_real:-$home_dir}" = "$root_real" ]; then
    return 0
  fi
  warn "get.sh is running as root, but HOME is $home_dir, which is not root's home folder."
  warn "Installing this way would leave files owned by root in that folder."
  warn "Run it again as yourself, without sudo. Nothing was installed."
  exit 1
}

# Sets os, machine, arch_note and target, or fails on an unsupported platform.
detect_target() {
  step="detect the platform"
  os=${LIMPID_TEST_UNAME_S:-$(uname -s 2>/dev/null)}
  machine=${LIMPID_TEST_UNAME_M:-$(uname -m 2>/dev/null)}
  os_release=$(uname -r 2>/dev/null)
  arch=$machine

  # Under Rosetta an Apple silicon Mac reports x86_64: install the native build.
  if [ "$os" = Darwin ] && [ "$arch" = x86_64 ]; then
    translated=${LIMPID_TEST_PROC_TRANSLATED:-$(sysctl -n sysctl.proc_translated 2>/dev/null)}
    if [ "$translated" = 1 ]; then
      arch=arm64
      arch_note=" (running under Rosetta; native arm64)"
    fi
  fi

  supported="macOS or Linux on a 64-bit Intel/AMD (x86_64) or ARM (arm64) processor"
  case $os in
    Darwin)
      case $arch in
        arm64 | aarch64) target=aarch64-apple-darwin ;;
        x86_64) target=x86_64-apple-darwin ;;
      esac
      ;;
    Linux)
      case $arch in
        x86_64 | amd64) target=x86_64-unknown-linux-gnu ;;
        aarch64 | arm64) target=aarch64-unknown-linux-gnu ;;
      esac
      ;;
  esac
  if [ -z "$target" ]; then
    fail "$step" "$supported" "operating system '$os' on processor '$machine'"
  fi

  # The Linux builds link against glibc and do not run on musl (Alpine).
  if [ "$os" = Linux ] && [ -z "${LIMPID_TEST_UNAME_S:-}" ]; then
    if [ -f /etc/alpine-release ] || { ldd --version 2>&1 | grep -qi musl; }; then
      target=
      fail "$step" "a Linux system that uses glibc" \
        "a musl-based system (such as Alpine); build from source with ./install.sh instead"
    fi
  fi
}

# Sets base_url, release_label and curl_protocols.
resolve_release() {
  step="choose the release"
  if [ -n "${LIMPID_VERSION:-}" ]; then
    case $LIMPID_VERSION in
      *[!A-Za-z0-9._-]*)
        fail "$step" "LIMPID_VERSION to be a release tag such as v0.1.0" "'$LIMPID_VERSION'"
        ;;
    esac
    release_label=$LIMPID_VERSION
    base_url="https://github.com/$REPO/releases/download/$LIMPID_VERSION"
  else
    release_label=latest
    base_url="https://github.com/$REPO/releases/latest/download"
  fi
  if [ -n "${LIMPID_RELEASE_URL:-}" ]; then
    base_url=${LIMPID_RELEASE_URL%/}
    release_label="$release_label (custom download location)"
  fi
  case $base_url in
    https://*) curl_protocols='=https' ;;
    http://*) curl_protocols='=http,https' ;;
    file://*) curl_protocols='=file' ;;
    *)
      fail "$step" "LIMPID_RELEASE_URL to start with https://, http:// or file://" "'$base_url'"
      ;;
  esac
}

# download URL DESTINATION; on failure, download_error holds curl's message.
download() {
  download_error=$(curl --fail --silent --show-error --location \
    --proto "$curl_protocols" --proto-redir "$curl_protocols" \
    --retry 2 --output "$2" "$1" 2>&1)
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print tolower($1) }'
    return 0
  fi
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{ print tolower($1) }'
    return 0
  fi
  return 0
}

# True when the tool can really run. On macOS /usr/bin/cc and /usr/bin/git are
# stubs that open an install dialog unless the developer tools are present.
has_tool() {
  tool_path=$(command -v "$1" 2>/dev/null) || return 1
  if [ "$os" = Darwin ]; then
    case $tool_path in
      /usr/bin/*) xcode-select -p >/dev/null 2>&1 || return 1 ;;
    esac
  fi
  return 0
}

can_build_grammars() {
  has_tool cc && has_tool git
}

claude_code_present() {
  [ -d "${CLAUDE_CONFIG_DIR:-$home_dir/.claude}" ] || [ -d "$home_dir/.claude" ] ||
    command -v claude >/dev/null 2>&1
}

codex_present() {
  [ -d "${CODEX_HOME:-$home_dir/.codex}" ] || [ -d "$home_dir/.codex" ] ||
    command -v codex >/dev/null 2>&1
}

pi_present() {
  [ -d "${PI_CODING_AGENT_DIR:-$home_dir/.pi}" ] || [ -d "$home_dir/.pi" ] ||
    command -v pi >/dev/null 2>&1
}

fetch_and_verify() {
  step="download the release"
  command -v curl >/dev/null 2>&1 ||
    fail "$step" "the curl program, to download files" "no curl on this computer"
  tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/limpid-install.XXXXXX" 2>&1) || {
    found=$tmp_dir
    tmp_dir=
    fail "create a temporary folder" "a writable temporary folder" "$found"
  }

  say "Downloading $asset ($release_label)"
  download "$base_url/$asset" "$tmp_dir/$asset" ||
    fail "$step" "the file $asset at $base_url/$asset" "$download_error"
  download "$base_url/SHA256SUMS" "$tmp_dir/SHA256SUMS" ||
    fail "$step" "the checksum list at $base_url/SHA256SUMS" "$download_error"

  step="verify the checksum"
  expected_sum=$(awk -v name="$asset" '
    { file = $2; sub(/^\*/, "", file) }
    file == name { print tolower($1); exit }' "$tmp_dir/SHA256SUMS")
  [ -n "$expected_sum" ] ||
    fail "$step" "a line for $asset in SHA256SUMS" "no such line"
  actual_sum=$(sha256_of "$tmp_dir/$asset")
  [ -n "$actual_sum" ] ||
    fail "$step" "the sha256sum or shasum program, to check the download" "neither is on this computer"
  [ "$actual_sum" = "$expected_sum" ] ||
    fail "$step" "checksum $expected_sum for $asset" \
      "checksum $actual_sum (the download is damaged or was altered)"
  say "Checksum verified"
}

unpack() {
  step="unpack the release"
  # Warnings from tar go to a file, so they cannot pass for archive members.
  listing=$(tar -tzf "$tmp_dir/$asset" 2>"$tmp_dir/tar-errors") ||
    fail "$step" "a readable .tar.gz archive" "$(cat "$tmp_dir/tar-errors")"
  listing=$(printf '%s\n' "$listing" | sed -e 's|^\./||' -e '/^$/d' | LC_ALL=C sort | tr '\n' ' ')
  [ "$listing" = "limpid limpid-core limpid-view " ] ||
    fail "$step" "exactly three files in the archive: $BINARIES" "$listing"

  mkdir "$tmp_dir/unpacked" ||
    fail "$step" "to create a folder inside the temporary folder" "mkdir failed"
  found=$(tar -xzf "$tmp_dir/$asset" -C "$tmp_dir/unpacked" 2>&1) ||
    fail "$step" "the archive to unpack" "$found"
  for name in $BINARIES; do
    if [ ! -f "$tmp_dir/unpacked/$name" ] || [ -L "$tmp_dir/unpacked/$name" ]; then
      fail "$step" "$name to be a regular file in the archive" "something else"
    fi
  done
}

install_binaries() {
  step="install the programs"
  found=$(mkdir -p "$bin_dir" 2>&1) ||
    fail "$step" "to create the folder $bin_dir" "$found"
  for name in $BINARIES; do
    [ ! -d "$bin_dir/$name" ] ||
      fail "$step" "$bin_dir/$name to be a file or absent" "a folder with that name"
  done

  # Stage beside the destination so each mv is a rename on one filesystem.
  stage_dir=$(mktemp -d "$bin_dir/.limpid-install.XXXXXX" 2>&1) || {
    found=$stage_dir
    stage_dir=
    fail "$step" "permission to write in $bin_dir" "$found"
  }
  for name in $BINARIES; do
    found=$(cp "$tmp_dir/unpacked/$name" "$stage_dir/$name" 2>&1) ||
      fail "$step" "to copy $name into $bin_dir" "$found"
    found=$(chmod 755 "$stage_dir/$name" 2>&1) ||
      fail "$step" "to make $name executable" "$found"
    if [ "$os" = Darwin ] && command -v xattr >/dev/null 2>&1; then
      xattr -d com.apple.quarantine "$stage_dir/$name" >/dev/null 2>&1 || :
    fi
  done
  for name in $BINARIES; do
    found=$(mv -f "$stage_dir/$name" "$bin_dir/$name" 2>&1) ||
      fail "$step" "to move $name into $bin_dir" "$found"
  done
  binaries_installed=1
  say "Installed limpid, limpid-core and limpid-view in $bin_dir"
}

# The programs are in place: make sure this system can start them. A build
# made for a newer C library (the Linux builds need glibc 2.35) fails here.
check_binaries_start() {
  step="start the installed programs"
  found=$("$bin_dir/limpid" --help 2>&1 >/dev/null) ||
    fail_cannot_start limpid "$found"
  # limpid-core has no --help; `instructions` only prints text.
  found=$("$bin_dir/limpid-core" instructions 2>&1 >/dev/null) ||
    fail_cannot_start limpid-core "$found"
}

# fail_cannot_start NAME OUTPUT
fail_cannot_start() {
  fail "$step" "$1 to start" \
    "this build of Limpid does not run on this system; build from source instead (clone the repository and run ./install.sh). $1 said: ${2:-nothing}"
}

# Launcher entry and icon (Linux), or Limpid.app (macOS).

# The same bytes as assets/limpid.svg; scripts/test-get.sh compares them.
print_icon() {
  cat <<'EOF'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <!-- A response as three text blocks, the current one lit, lifting off the
       page behind it. Colours are the viewer's dark theme: bg, ink, teal. -->
  <clipPath id="page"><rect x="14.75" y="10.5" width="29" height="37" rx="4"/></clipPath>
  <rect width="64" height="64" rx="14" fill="#0c1015"/>
  <rect x="14.75" y="10.5" width="29" height="37" rx="4" fill="#e8eeed" opacity=".26"/>
  <g fill="#7cdec7">
    <g opacity=".3">
      <rect x="20.25" y="16.5" width="29" height="5" rx="2.5"/>
      <rect x="20.25" y="44" width="29" height="9.5" rx="2.5"/>
    </g>
    <!-- Brighter where the blocks overlap the page. -->
    <g opacity=".38" clip-path="url(#page)">
      <rect x="20.25" y="16.5" width="29" height="5" rx="2.5"/>
      <rect x="20.25" y="44" width="29" height="9.5" rx="2.5"/>
    </g>
    <rect x="20.25" y="23" width="29" height="19.5" rx="2.5"/>
  </g>
</svg>
EOF
}

# assets/limpid.desktop with the installed program's full path: a launcher may
# not have the bin folder on its PATH.
print_launcher_entry() {
  cat <<'EOF'
[Desktop Entry]
Type=Application
Name=Limpid
Comment=Keyboard-driven reader for Markdown and agent responses
EOF
  printf 'Exec="%s" %%F\n' "$bin_dir/limpid"
  cat <<'EOF'
Icon=limpid
Terminal=false
Categories=Utility;Viewer;
StartupWMClass=limpid
MimeType=text/markdown;
X-Limpid-Installer=true
EOF
}

# replace_file PATH: write stdin to PATH by way of a file beside it.
replace_file() {
  cat >"$1.limpid-new" && chmod 644 "$1.limpid-new" && mv -f "$1.limpid-new" "$1" && return 0
  rm -f "$1.limpid-new"
  return 1
}

# The viewer writes the app itself. An older release cannot, and says so.
install_app() {
  if found=$("$bin_dir/limpid-view" --install-app "$applications_dir" 2>&1); then
    say "Added Limpid to your applications ($applications_dir/Limpid.app)"
    return 0
  fi
  warn "Warning: Limpid is not in your applications; it still opens from a terminal."
  warn "limpid-view said: $(printf '%s\n' "$found" | sed -n 1p)"
}

# Limpid works without its launcher entry, so nothing here is a failure.
install_launcher() {
  step="add Limpid to the application launcher"
  if [ "$os" = Darwin ]; then
    install_app
    return 0
  fi
  entry="$data_dir/applications/limpid.desktop"
  icon_dir="$data_dir/icons/hicolor/scalable/apps"
  if ! { mkdir -p "$data_dir/applications" "$icon_dir" &&
    print_icon | replace_file "$icon_dir/limpid.svg"; } 2>/dev/null; then
    warn "Warning: could not write to $data_dir, so Limpid is not in your application launcher."
    return 0
  fi
  # An entry without our mark is the user's own.
  if [ -e "$entry" ] && ! grep -q '^X-Limpid-Installer=true$' "$entry"; then
    say "Kept your own launcher entry, $entry"
    return 0
  fi
  # These characters have a meaning of their own in an Exec line.
  case $bin_dir in
    *[\"\`\$%\\]*)
      warn "Warning: $bin_dir has a character a launcher entry cannot hold, so Limpid is not in your application launcher."
      return 0
      ;;
  esac
  if ! print_launcher_entry | replace_file "$entry" 2>/dev/null; then
    warn "Warning: could not write $entry, so Limpid is not in your application launcher."
    return 0
  fi
  say "Added Limpid to the application launcher ($entry)"
}

sync_grammars() {
  step="build the syntax highlighting grammars"
  if ! can_build_grammars; then
    say "Skipped building extra syntax highlighting: that needs a C compiler and git."
    say "Eight languages are built in. To add more later, run: limpid-core grammars sync"
    return 0
  fi
  say "Building syntax highlighting grammars (limpid-core grammars sync)"
  if "$bin_dir/limpid-core" grammars sync; then
    return 0
  fi
  warn "Warning: limpid-core grammars sync did not finish. Limpid still works, and"
  warn "eight languages are built in. To try again later, run: limpid-core grammars sync"
}

setup_claude() {
  step="register the Claude Code plugin"
  if [ "$run_setup" = 0 ]; then
    say "Skipped the Claude Code plugin (--no-setup)."
    return 0
  fi
  if ! claude_code_present; then
    say "Claude Code was not found, so its plugin was not registered."
    return 0
  fi
  say "Registering the Claude Code plugin (limpid setup claude)"
  setup_output=$("$bin_dir/limpid" setup claude 2>&1)
  setup_status=$?
  if [ -n "$setup_output" ]; then
    printf '%s\n' "$setup_output" | sed 's/^/  /'
  fi
  # Setup refuses on purpose, such as for settings it cannot edit safely, and
  # has just said what to add by hand. That is not an installer failure.
  if [ "$setup_status" -ne 0 ]; then
    warn ""
    warn "Limpid is installed, but it is not connected to Claude Code yet."
    warn "Follow the message above, or fix what it names and run: $bin_dir/limpid setup claude"
    setup_declined=1
    return 0
  fi
  claude_registered=1
  say "Claude Code plugin registered"
}

# setup_other AGENT NAME: connect Limpid to Codex or pi when it is installed.
# Says nothing about an agent that is not: Claude Code is the one the next
# steps are written for.
setup_other() {
  step="connect Limpid to $2"
  [ "$run_setup" = 1 ] || return 0
  "$1_present" || return 0
  say "Connecting Limpid to $2 (limpid setup $1)"
  setup_output=$("$bin_dir/limpid" setup "$1" 2>&1)
  setup_status=$?
  if [ -n "$setup_output" ]; then
    printf '%s\n' "$setup_output" | sed 's/^/  /'
  fi
  # As for Claude Code: a refusal has said what to do, and is not a failure.
  if [ "$setup_status" -ne 0 ]; then
    warn ""
    warn "Limpid is installed, but it is not connected to $2 yet."
    warn "Follow the message above, or fix what it names and run: $bin_dir/limpid setup $1"
  fi
}

# Print the line to add when bin_dir is not on PATH.
path_hint() {
  case ":${PATH:-}:" in
    *":$bin_dir:"*) return 0 ;;
  esac
  shown=$bin_dir
  if [ -n "$home_dir" ]; then
    case $bin_dir in
      "$home_dir"/*) shown="\$HOME${bin_dir#"$home_dir"}" ;;
    esac
  fi
  line="export PATH=\"$shown:\$PATH\""
  # The profile names are shown to the reader, never expanded.
  # shellcheck disable=SC2088
  case ${SHELL##*/} in
    zsh) profile="~/.zshrc" ;;
    bash)
      if [ "$os" = Darwin ]; then profile="~/.bash_profile"; else profile="~/.bashrc"; fi
      ;;
    fish)
      profile="~/.config/fish/config.fish"
      line="fish_add_path \"$shown\""
      ;;
    *) profile="~/.profile" ;;
  esac
  warn ""
  warn "Warning: $bin_dir is not on your PATH, so the limpid command will not be found yet."
  warn "Add this line to $profile, then open a new terminal:"
  warn ""
  warn "  $line"
}

next_steps() {
  say ""
  if [ "$claude_registered" = 1 ]; then
    say "1. Restart Claude Code: quit it and open it again."
    say "2. In any conversation, type /read and press Enter."
    say "3. The latest response opens in a Limpid window. Press c to comment, then type :wq to send your comments back."
    return 0
  fi
  if [ "$setup_declined" = 1 ]; then
    say "1. Connect Limpid to Claude Code: follow the message above, or run: $bin_dir/limpid setup claude"
  else
    say "1. When Claude Code is installed, run: $bin_dir/limpid setup claude"
  fi
  say "2. Restart Claude Code: quit it and open it again."
  say "3. In any conversation, type /read and press Enter. The latest response opens in a Limpid window."
}

dry_run_report() {
  say "Dry run for $target, release $release_label. Nothing will be changed."
  say "Would download $base_url/$asset"
  say "Would download $base_url/SHA256SUMS and verify the checksum"
  say "Would install limpid, limpid-core and limpid-view (mode 755) into $bin_dir"
  if [ "$os" = Linux ]; then
    say "Would add Limpid and its icon to the application launcher, under $data_dir"
  else
    say "Would add Limpid.app to $applications_dir"
  fi
  if can_build_grammars; then
    say "Would run $bin_dir/limpid-core grammars sync"
  else
    say "Would skip limpid-core grammars sync (needs a C compiler and git; eight languages are built in)"
  fi
  if [ "$run_setup" = 0 ]; then
    say "Would skip limpid setup claude (--no-setup)"
  elif claude_code_present; then
    say "Would run $bin_dir/limpid setup claude"
  else
    say "Would skip limpid setup claude (Claude Code was not found)"
  fi
  if [ "$run_setup" = 1 ] && codex_present; then
    say "Would run $bin_dir/limpid setup codex"
  fi
  if [ "$run_setup" = 1 ] && pi_present; then
    say "Would run $bin_dir/limpid setup pi"
  fi
  case ":${PATH:-}:" in
    *":$bin_dir:"*) ;;
    *) say "Would warn that $bin_dir is not on your PATH" ;;
  esac
  say "Dry run: nothing was installed"
}

main() {
  dry_run=0
  run_setup=1
  for argument in "$@"; do
    case $argument in
      --dry-run) dry_run=1 ;;
      --no-setup) run_setup=0 ;;
      -h | --help)
        usage
        exit 0
        ;;
      *)
        warn "get.sh: unknown option: $argument"
        warn "Run with --help to see the options."
        exit 2
        ;;
    esac
  done

  step="start"
  failure_reported=0
  binaries_installed=0
  claude_registered=0
  setup_declined=0
  tmp_dir=
  stage_dir=
  target=
  arch_note=
  os=unknown
  machine=unknown
  os_release=
  release_label=latest
  bin_dir=
  data_dir=
  applications_dir=
  home_dir=${HOME:-}
  home_real=
  if [ -n "$home_dir" ]; then
    home_real=$(cd "$home_dir" 2>/dev/null && pwd -P) || home_real=
  fi
  custom_url=${LIMPID_RELEASE_URL:-}
  custom_url=${custom_url%/}
  # curl names a file:// address by its path alone and any other by its host.
  custom_url_rest=${custom_url#*://}
  case $custom_url in
    file://*) ;;
    *)
      custom_url_rest=${custom_url_rest%%/*}
      custom_url_rest=${custom_url_rest##*@}
      custom_url_rest=${custom_url_rest%%:*}
      ;;
  esac
  custom_prefix=${PREFIX:-}
  custom_prefix=${custom_prefix%/}
  user_name=$(id -un 2>/dev/null) || user_name=
  host_name=$(uname -n 2>/dev/null) || host_name=

  refuse_root_in_another_home

  trap 'on_exit $?' EXIT
  trap on_signal INT TERM HUP

  detect_target
  asset="limpid-$target.tar.gz"
  resolve_release

  step="choose the install folder"
  if [ -n "${PREFIX:-}" ]; then
    bin_dir="${PREFIX%/}/bin"
    data_dir="${PREFIX%/}/share"
    applications_dir="${PREFIX%/}/Applications"
  elif [ -n "$home_dir" ]; then
    bin_dir="$home_dir/.local/bin"
    data_dir=${XDG_DATA_HOME:-"$home_dir/.local/share"}
    applications_dir="$home_dir/Applications"
  else
    fail "$step" "HOME or PREFIX to be set" "neither is set"
  fi

  if [ "$dry_run" = 1 ]; then
    dry_run_report
    exit 0
  fi

  fetch_and_verify
  unpack
  install_binaries
  check_binaries_start
  install_launcher
  sync_grammars
  setup_claude
  setup_other codex Codex
  setup_other pi pi
  path_hint
  next_steps
}

main "$@"
