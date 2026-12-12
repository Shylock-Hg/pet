#!/usr/bin/env bash
# Run after cargo build -p petd -p petctl. Requires jq.
set -euo pipefail

work=$(mktemp -d)
pid=
stop_daemon() {
    kill -TERM "$pid"
    wait "$pid"
    pid=
}
cleanup() {
    if [[ -n $pid ]]; then stop_daemon || true; fi
    rm -r -- "$work"
}
trap cleanup EXIT

export PET_STATE_FILE="$work/pet.json"
unset PET_NO_STATE PET_API_TOKEN
start_daemon() {
    : > "$work/log"
    target/debug/petd --listen 127.0.0.1:0 --no-sound "$@" > "$work/log" &
    pid=$!
    for attempt in {1..100}; do
        PET_URL=$(awk '/^  listen:/ {print $2}' "$work/log")
        if [[ -n $PET_URL ]]; then
            export PET_URL
            return
        fi
        kill -0 "$pid"
        sleep .05
    done
    echo 'Timed out waiting for petd' >&2
    return 1
}

export PET_SPECIES=slime
start_daemon --name Saved
target/debug/petctl interact feed | jq -e '.pet.species == "slime"'
target/debug/petctl alert Quick >/dev/null
target/debug/petctl dismiss-oldest >/dev/null
stop_daemon
test "$(grep -cFx '[info] Quick: Quick' "$work/log")" = 1
jq -e '.name == "Saved" and .xp == 3' "$PET_STATE_FILE"
cp "$PET_STATE_FILE" "$work/original"

start_daemon --no-state --name Fresh --species fox
target/debug/petctl state | jq -e '.pet | .name == "Fresh" and .species == "fox"'
stop_daemon
cmp "$work/original" "$PET_STATE_FILE"

PET_NO_STATE=1 start_daemon --name Ephemeral
target/debug/petctl state | jq -e '.pet | .name == "Ephemeral" and .xp == 0'
stop_daemon
cmp "$work/original" "$PET_STATE_FILE"

echo 'broken JSON' > "$PET_STATE_FILE"
start_daemon --name Recovered
stop_daemon
grep -Fx 'broken JSON' "$PET_STATE_FILE".corrupt-*
jq -e '.name == "Recovered"' "$PET_STATE_FILE"
