#!/usr/bin/env bash
# Start a Linux build of Keybard Overlay once without a board and check it: the API answers
# with its origin rules, the overlay page loads in WebKitGTK, and it quits cleanly.
# Run under a display and a session bus, for example:
#   xvfb-run -a dbus-run-session -- scripts/linux_smoke.sh <program> <name> [port]
# Writes <name>.log and <name>-*.txt/json in the current folder; exits non-zero on a failure.
set -u
PROGRAM=$1
NAME=$2
PORT=${3:-5391}
DATA=$(mktemp -d)
unset WAYLAND_DISPLAY GDK_BACKEND

"$PROGRAM" --diagnose --only-serial none > "$NAME-diagnose.txt" 2>&1
cat "$NAME-diagnose.txt"

"$PROGRAM" --port "$PORT" --data-dir "$DATA" --only-serial none \
  --no-open --offscreen --exit-after 40 > "$NAME.log" 2>&1 &
PID=$!
for _ in $(seq 1 60); do
  curl -sf "http://127.0.0.1:$PORT/api/host/bootstrap" > "$NAME-bootstrap.json" && break
  sleep 0.5
done
sleep 8
curl -s "http://127.0.0.1:$PORT/api/host/state" > "$NAME-state.json"
URL="http://127.0.0.1:$PORT/api/host/state"
{
  curl -s -o /dev/null -w 'github.io origin: %{http_code}\n' \
    -H 'Origin: https://svalboard.github.io' "$URL"
  curl -s -o /dev/null -w 'keybard origin: %{http_code}\n' \
    -H 'Origin: https://keybard.svalboard.com' "$URL"
} > "$NAME-origin.txt"
wait "$PID"
CODE=$?
cat "$NAME.log"
echo "--- $NAME results"
FAIL=0
check() { if eval "$2"; then echo "PASS: $1"; else echo "FAIL: $1"; FAIL=1; fi; }
check "GDK_BACKEND=x11 set by the app" "grep -q '^GDK_BACKEND=x11' $NAME-diagnose.txt"
check "API answers (bootstrap)" "grep -q token $NAME-bootstrap.json"
check "API answers (state)" "test -s $NAME-state.json"
check "github.io origin refused" "grep -q 'github.io origin: 403' $NAME-origin.txt"
check "keybard origin allowed" "grep -q 'keybard origin: 200' $NAME-origin.txt"
check "overlay page loaded" "grep -q 'overlay page loaded' $NAME.log"
check "boards released at exit" "grep -q 'boards released' $NAME.log"
check "exit code 0 (got $CODE)" "test $CODE -eq 0"
rm -rf "$DATA"
exit $FAIL
