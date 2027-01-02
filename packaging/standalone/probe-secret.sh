#!/bin/sh
set -eu
# Run only under dbus-run-session with a private ephemeral HOME.
: "${TMPDIR:?private scratch required}"
test "$HOME" = "$TMPDIR"
export XDG_RUNTIME_DIR="$TMPDIR/run"
mkdir -m 700 "$XDG_RUNTIME_DIR"
openssl rand -hex 32 | gnome-keyring-daemon --foreground --unlock --components=secrets > /dev/null &
daemon=$!
trap 'kill "$daemon" 2>/dev/null || true; wait "$daemon" || true' EXIT
sleep 1
python3 -B -c 'from client import probe_keyring; probe_keyring()'
