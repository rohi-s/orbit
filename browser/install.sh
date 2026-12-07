#!/usr/bin/env bash
# Install Orbit's browser bridge: the native-messaging helper, its manifest, and an unpacked extension
# ready to load.
#
# Usage:
#   ./install.sh                          # Firefox (this laptop's browser)
#   ./install.sh chromium <extension-id>  # Chromium; the id comes from chrome://extensions after loading
#
# The extension itself is *not* installed by this script, because neither browser lets a shell script
# install one. It builds the unpacked directory and tells you the one thing to click. See README.md.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
target="${1:-firefox}"
host_name="dev.orbit.browser"
ext_id="orbit-browser@rohit.local"

# Where the helper lives once installed. Deliberately not inside the repo: the native-messaging manifest
# holds an absolute path, and a manifest pointing into a working tree breaks the moment the tree moves.
host_dir="${XDG_DATA_HOME:-$HOME/.local/share}/orbit"
host_path="$host_dir/orbit-browser-host.py"

build="$here/build/$target"

say() { printf '  %s\n' "$*"; }

# ── the helper ──────────────────────────────────────────────────────────────────────────────────

install -d "$host_dir"
install -m 755 "$here/host/orbit-browser-host.py" "$host_path"
say "helper       $host_path"

if [[ ! -r "${XDG_STATE_HOME:-$HOME/.local/state}/orbit/api_token" ]]; then
  say "WARNING: no API token at \${XDG_STATE_HOME:-~/.local/state}/orbit/api_token."
  say "         orbitd writes it at startup. Start the daemon before testing."
fi

# ── the unpacked extension ──────────────────────────────────────────────────────────────────────

rm -rf "$build"
install -d "$build/src"
install -m 644 "$here/manifests/manifest.$target.json" "$build/manifest.json"
install -m 644 "$here/src/background.js" "$here/src/content.js" "$build/src/"
say "extension    $build"

# ── the native-messaging manifest ───────────────────────────────────────────────────────────────

write_manifest() {
  local dir="$1" allowed="$2"
  install -d "$dir"
  cat >"$dir/$host_name.json" <<JSON
{
  "name": "$host_name",
  "description": "Orbit browser media bridge",
  "path": "$host_path",
  "type": "stdio",
  $allowed
}
JSON
  say "manifest     $dir/$host_name.json"
}

case "$target" in
firefox)
  # Both locations, on purpose. Fedora's Firefox 153 keeps its profile under ~/.config/mozilla (XDG
  # base directories), while the traditional native-messaging path is ~/.mozilla — and which one a
  # given build reads is a detail that has changed between releases. Writing both is two small files
  # and removes an hour of "the host is not there" debugging.
  write_manifest "$HOME/.mozilla/native-messaging-hosts" "\"allowed_extensions\": [\"$ext_id\"]"
  write_manifest "${XDG_CONFIG_HOME:-$HOME/.config}/mozilla/native-messaging-hosts" \
    "\"allowed_extensions\": [\"$ext_id\"]"
  echo
  say "Now load it, once per Firefox run:"
  say "  about:debugging#/runtime/this-firefox  ->  Load Temporary Add-on  ->  $build/manifest.json"
  echo
  say "Release Firefox refuses unsigned extensions permanently, so a temporary load is the only"
  say "install that needs no signing — and it is lost on restart. For a permanent one, submit the"
  say "same directory to addons.mozilla.org as an unlisted add-on and install the signed .xpi it"
  say "returns. See README.md #installing."
  ;;
chromium)
  id="${2:-}"
  if [[ -z "$id" ]]; then
    echo "chromium needs the extension id: ./install.sh chromium <id>" >&2
    echo "Load $build in chrome://extensions with Developer mode on, then re-run with the id it shows." >&2
    exit 2
  fi
  for dir in "${XDG_CONFIG_HOME:-$HOME/.config}"/{chromium,google-chrome}/NativeMessagingHosts; do
    write_manifest "$dir" "\"allowed_origins\": [\"chrome-extension://$id/\"]"
  done
  ;;
*)
  echo "unknown target '$target' — expected firefox or chromium" >&2
  exit 2
  ;;
esac
