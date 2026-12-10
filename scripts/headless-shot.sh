#!/usr/bin/env bash
# headless-shot.sh — headless visual capture of the lh-app (GPUI) desktop app.
#
# Recipe (verified in /tmp probe VIS + VIS2, see REPORTs in scratch):
#   nested sway with wlroots headless backend + grim screenshot. No Xvfb,
#   no real display is disturbed.
#
# PREREQUISITES (must be on PATH):
#   sway, grim, dbus-run-session, setsid
#   (also: a built debug binary at target/debug/learnharness, or --binary)
#
# CRITICAL: the app must be launched with cwd = repo root. Pi sidecar
# discovery (lh-pi-client::SidecarConfig::discover / exe-relative fallback)
# is cwd-relative in the dev layout; launching from elsewhere fails to
# find sidecar/pi-host (orchestrator-confirmed). This script cd's to the
# repo root itself before launching (override with --repo-root).
#
# Seed data: point --data-dir at a scratch LH_DATA_DIR seeded with chat
# records (shape: see learnharness/tests/fixtures/golden-data/chats/*).
# --auth-file defaults to <parent-of-data-dir>/auth.json ("{}" is fine).
# Never point this at real user data: LH_DATA_DIR/LH_AUTH_FILE are always
# overridden here, and LH_IGNORE_ENV_KEYS=1 is forced.
#
# Usage:
#   scripts/headless-shot.sh --data-dir DIR --auth-file FILE \
#       --open CHAT_ID --size 1440x900 --out-res 1600x1000 \
#       --wait 14 --out /tmp/shot.png [--binary PATH] [--no-smoke]
#
#   --home      launch with no --open (Home surface; needs no --open)
#   --settings [--settings-tab TAB]   pass through app launch flags
#   --wait N    seconds after launching the app before grim captures
#               (first-paint series: run once per wait value, e.g. 2, 5, 14)
#   --keep-runtime  keep the scratch runtime dir (logs) instead of deleting
#   --smoke     --smoke runs `binary --smoke` against the same scratch env
#               first and aborts the capture if it fails (default on;
#               --no-smoke disables)
#
# Exit codes: 0 capture ok; 2 sway socket/preflight failure; 3 smoke
# failure; 4 app died early or grim failed.
#
# Screenshots go wherever --out says. Never commit captures into the repo.
set -u

DATA_DIR=""
AUTH_FILE=""
CHAT_ID=""
SIZE="1440x900"
OUT_RES="1600x1000"
WAIT="14"
OUT=""
BINARY=""
REPO_ROOT=""
SMOKE=1
KEEP_RUNTIME=0
HOME_MODE=0
SETTINGS=0
SETTINGS_TAB=""
# wave-9 (additive): --home launches with no --open (Home/graph surface);
# --settings/--settings-tab pass through to the app's launch flags.

usage() {
  sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    --auth-file) AUTH_FILE="$2"; shift 2 ;;
    --open) CHAT_ID="$2"; shift 2 ;;
    --size) SIZE="$2"; shift 2 ;;
    --out-res) OUT_RES="$2"; shift 2 ;;
    --wait) WAIT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --binary) BINARY="$2"; shift 2 ;;
    --repo-root) REPO_ROOT="$2"; shift 2 ;;
    --no-smoke) SMOKE=0; shift ;;
    --home) HOME_MODE=1; shift ;;
    --settings) SETTINGS=1; shift ;;
    --settings-tab) SETTINGS_TAB="$2"; shift 2 ;;
    --keep-runtime) KEEP_RUNTIME=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown arg: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[ -n "$DATA_DIR" ] || { echo "--data-dir is required" >&2; exit 2; }
[ "$HOME_MODE" = 1 ] || [ -n "$CHAT_ID" ] || { echo "--open <chat_id> is required (or --home)" >&2; exit 2; }
[ -n "$OUT" ] || { echo "--out <png> is required" >&2; exit 2; }
[ -n "$AUTH_FILE" ] || AUTH_FILE="$(dirname "$DATA_DIR")/auth.json"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
[ -n "$REPO_ROOT" ] || REPO_ROOT="$(dirname "$SCRIPT_DIR")"
[ -n "$BINARY" ] || BINARY="$REPO_ROOT/target/debug/learnharness"

for tool in sway grim dbus-run-session setsid; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "missing prerequisite: $tool (install sway/grim/dbus)" >&2; exit 2; }
done
[ -x "$BINARY" ] || { echo "binary not executable: $BINARY (build: cargo build -p lh-app)" >&2; exit 2; }
[ -d "$DATA_DIR" ] || { echo "data dir not found: $DATA_DIR" >&2; exit 2; }
[ -f "$AUTH_FILE" ] || { echo "auth file not found: $AUTH_FILE (use a scratch {} file)" >&2; exit 2; }

mkdir -p "$(dirname "$OUT")"
OUT_ABS="$(cd "$(dirname "$OUT")" && pwd)/$(basename "$OUT")"

# --- smoke first (backend + sidecar + seed enumeration) -------------------
if [ "$SMOKE" = 1 ]; then
  echo "== smoke =="
  ( cd "$REPO_ROOT" && LH_DATA_DIR="$DATA_DIR" LH_AUTH_FILE="$AUTH_FILE" \
      LH_IGNORE_ENV_KEYS=1 timeout 40 "$BINARY" --smoke ) || {
    echo "SMOKE FAILED" >&2; exit 3; }
fi

# --- scratch runtime dir + nested headless sway ---------------------------
RUNTIME="$(mktemp -d /tmp/lh-headless.XXXXXX)"
chmod 700 "$RUNTIME"
export XDG_RUNTIME_DIR="$RUNTIME"
unset WAYLAND_DISPLAY

cat > "$RUNTIME/sway.conf" <<EOF
output HEADLESS-1 resolution ${OUT_RES} position 0 0
EOF

SWAY_PID=""
APP_PID=""
cleanup() {
  [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null
  [ -n "$SWAY_PID" ] && kill -TERM -"$SWAY_PID" 2>/dev/null
  sleep 1
  pkill -f "sway -c $RUNTIME/sway.conf" 2>/dev/null
  wait 2>/dev/null
  if [ "$KEEP_RUNTIME" = 1 ]; then
    echo "runtime kept: $RUNTIME"
  else
    rm -rf "$RUNTIME"
  fi
}
trap cleanup EXIT INT TERM

setsid env WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1 \
  dbus-run-session -- sway -c "$RUNTIME/sway.conf" > "$RUNTIME/sway.log" 2>&1 &
SWAY_PID=$!

# wlroots names the socket wayland-N itself; glob-detect (preset names fail).
SOCK=""
for _ in $(seq 1 60); do
  SOCK="$(ls "$RUNTIME"/wayland-[0-9]* 2>/dev/null | grep -v lock | head -1)"
  [ -n "$SOCK" ] && break
  sleep 0.25
done
echo "socket: ${SOCK:-none}"
[ -n "$SOCK" ] || { echo "NO SWAY SOCKET" >&2; cat "$RUNTIME/sway.log" >&2; exit 2; }
export WAYLAND_DISPLAY="$(basename "$SOCK")"
echo "WAYLAND_DISPLAY=$WAYLAND_DISPLAY"

# --- launch app (cwd MUST be repo root: sidecar discovery is cwd-relative)
cd "$REPO_ROOT" || { echo "cannot cd to repo root: $REPO_ROOT" >&2; exit 2; }
APP_ARGS=(--size "$SIZE")
[ "$HOME_MODE" = 1 ] || APP_ARGS+=(--open "$CHAT_ID")
[ "$SETTINGS" = 1 ] && APP_ARGS+=(--settings)
[ -n "$SETTINGS_TAB" ] && APP_ARGS+=(--settings-tab "$SETTINGS_TAB")
# shellcheck disable=SC2086
LH_DATA_DIR="$DATA_DIR" LH_AUTH_FILE="$AUTH_FILE" LH_IGNORE_ENV_KEYS=1 \
  "$BINARY" "${APP_ARGS[@]}" \
  > "$RUNTIME/app.log" 2>&1 &
APP_PID=$!
echo "app pid $APP_PID (wait ${WAIT}s, out $OUT_ABS)"

sleep "$WAIT"
if ! kill -0 "$APP_PID" 2>/dev/null; then
  echo "APP EXITED EARLY" >&2
  tail -25 "$RUNTIME/app.log" >&2
  exit 4
fi

grim "$OUT_ABS" || {
  echo "grim FAILED rc=$?" >&2
  echo "--- app log tail ---" >&2; tail -25 "$RUNTIME/app.log" >&2 || true
  echo "--- sway log tail ---" >&2; tail -15 "$RUNTIME/sway.log" >&2 || true
  exit 4; }
kill "$APP_PID" 2>/dev/null; APP_PID=""

echo "--- app log tail ---"
tail -25 "$RUNTIME/app.log" || true
echo "--- sway log tail ---"
tail -15 "$RUNTIME/sway.log" || true
ls -lh "$OUT_ABS"
echo "CAPTURE OK $OUT_ABS"
