#!/usr/bin/env bash
# Usage: tools/pw-test-env.sh <command...>
# Runs the command with a private session bus, PipeWire and WirePlumber, so the PipeWire tests never
# touch the desktop's sound: no hardware, no bluetooth, no state kept. Needs `pipewire`,
# `wireplumber` and `dbus-run-session` in PATH.
set -euo pipefail

if [[ ${1:-} != --inside ]]; then
  for tool in pipewire wireplumber dbus-run-session pw-cli pw-play pw-link pw-metadata; do
    command -v "$tool" > /dev/null || { echo "pw-test-env: $tool is not installed" >&2; exit 1; }
  done
  root=$(mktemp -d "${TMPDIR:-/tmp}/moonbase-pw.XXXXXX")
  trap 'rm -rf "$root"' EXIT
  mkdir -m 700 "$root/runtime"
  mkdir -p "$root/state" "$root/config" "$root/wireplumber/wireplumber.conf.d"
  # A copy of WirePlumber's configuration, changed here; the system files stay as they are.
  cp -r "${WIREPLUMBER_CONFIG_DIR:-/usr/share/wireplumber}/." "$root/wireplumber/"
  # WirePlumber 0.4: its bluetooth part ends the daemon where there is no logind, and the
  # monitors of ALSA and of cameras would take the machine's hardware.
  if [[ -f $root/wireplumber/wireplumber.conf ]]; then
    sed -i '/name = bluetooth\.lua/d' "$root/wireplumber/wireplumber.conf"
  fi
  if [[ -f $root/wireplumber/main.lua.d/90-enable-all.lua ]]; then
    sed -i -E '/^(alsa|v4l2|libcamera)_monitor\.enable\(\)/d' "$root/wireplumber/main.lua.d/90-enable-all.lua"
  fi
  # WirePlumber 0.5 reads this instead.
  cat > "$root/wireplumber/wireplumber.conf.d/99-test.conf" <<'CONF'
wireplumber.profiles = {
  main = {
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
  }
}
CONF
  export XDG_RUNTIME_DIR="$root/runtime" PIPEWIRE_RUNTIME_DIR="$root/runtime"
  export XDG_STATE_HOME="$root/state" XDG_CONFIG_HOME="$root/config"
  export WIREPLUMBER_CONFIG_DIR="$root/wireplumber" BRIDGE_PIPEWIRE_LOG="$root/log"
  # The tests of screen capture run against any daemon that is asked for; those of audio make
  # devices, move the defaults and play, so they ask for a private one.
  export BRIDGE_PIPEWIRE_TEST=1 BRIDGE_PIPEWIRE_PRIVATE=1
  unset PIPEWIRE_REMOTE PULSE_SERVER
  dbus-run-session -- "${BASH_SOURCE[0]}" --inside "$@"
  exit
fi
shift

pipewire > "$BRIDGE_PIPEWIRE_LOG" 2>&1 &
daemon=$!
for _ in $(seq 50); do
  [[ -S $PIPEWIRE_RUNTIME_DIR/pipewire-0 ]] && break
  sleep 0.1
done
wireplumber >> "$BRIDGE_PIPEWIRE_LOG" 2>&1 &
manager=$!
# A test freezes the session manager to see what Bridge notices on its own.
export BRIDGE_PIPEWIRE_MANAGER=$manager
stop() {
  # A test that died may have left the manager frozen.
  kill -CONT "$manager" 2> /dev/null || true
  kill "$manager" "$daemon" 2> /dev/null || true
  wait "$manager" "$daemon" 2> /dev/null || true
}
trap stop EXIT
# Ready once the session manager has made its default metadata.
for _ in $(seq 50); do
  pw-metadata -l 2> /dev/null | grep -q '"default"' && break
  sleep 0.1
done
if ! kill -0 "$daemon" "$manager" 2> /dev/null; then
  echo "pw-test-env: PipeWire did not start:" >&2
  cat "$BRIDGE_PIPEWIRE_LOG" >&2
  exit 1
fi
"$@"
