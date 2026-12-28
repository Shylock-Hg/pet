#!/usr/bin/env bash
# Run from the repository root after cargo build -p pet-desktop.
# Requires KWin, Spectacle, KWayland development files, a C++ compiler,
# pkg-config, wayland-info, dbus-run-session, curl, jq and English Tesseract.
# --service runs pet with the shipped hardening under a real systemd user manager.
# --pause-audio tests layer-shell using an isolated ALSA file sink and a FIFO.
# The --redraw cases also require rust-gdb with Python.
set -euo pipefail

if [[ ${1:-} != --session ]]; then
    exec dbus-run-session -- bash "$0" --session "$@"
fi

if [[ ${2:-} == --service ]]; then
    # PrivateTmp isolates /tmp. Keep the test sockets and recorders visible.
    manager_bus="unix:path=$XDG_RUNTIME_DIR/bus"
    work=$(mktemp -d "$XDG_RUNTIME_DIR/pet-test.XXXXXXXX")
else
    work=$(mktemp -d)
fi
pet=
kwin=
cleanup() {
    if [[ -n ${pet:-} ]]; then
        kill -CONT "$pet" 2>/dev/null || true
        kill "$pet" 2>/dev/null || true
    fi
    if [[ -n ${kwin:-} ]]; then kill "$kwin" 2>/dev/null || true; fi
    wait || true
    rm -r -- "$work"
}
trap cleanup EXIT
export XDG_RUNTIME_DIR="$work" XDG_CONFIG_HOME="$work/config"
export WAYLAND_DISPLAY=pet-test-$$
unset WAYLAND_SOCKET DISPLAY PET_API_TOKEN
mkdir -p "$XDG_CONFIG_HOME"
printf '[Windows]\nPlacement=ZeroCornered\n' > "$XDG_CONFIG_HOME/kwinrc"

# Inject clicks only into this test compositor.
c++ -fPIC -x c++ - -o "$work/click" $(pkg-config --cflags --libs KWaylandClient Qt6Core wayland-client) <<'CPP'
#include <KWayland/Client/fakeinput.h>
#include <KWayland/Client/registry.h>
#include <QCoreApplication>
#include <QFile>
#include <QPointF>
#include <QThread>
#include <signal.h>
#include <wayland-client.h>

int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    auto display = wl_display_connect(nullptr);
    if (!display || (argc != 4 && argc != 5)) return 1;
    KWayland::Client::Registry registry;
    registry.create(display);
    registry.setup();
    wl_display_roundtrip(display);
    auto info = registry.interface(KWayland::Client::Registry::Interface::FakeInput);
    if (!info.name) return 1;
    auto input = registry.createFakeInput(info.name, info.version, &registry);
    input->authenticate("Pet desktop test", "Test controls in virtual KWin");
    input->requestPointerMoveAbsolute(QPointF(atoi(argv[1]), atoi(argv[2])));
    wl_display_roundtrip(display);
    QThread::msleep(100);
    int pid = 0;
    if (argc == 5 && QString(argv[4]) == "redraw") {
        // Keep the pointer connected while the client enters the debugger.
        const auto paused = qEnvironmentVariable("XDG_RUNTIME_DIR") + "/paused";
        for (int i = 0; i < 1000 && !QFile::exists(paused); ++i) QThread::msleep(10);
        if (!QFile::exists(paused)) return 1;
    } else if (argc == 5) {
        // Queue the click on the first bubble, then resume after expiry.
        pid = QString(argv[4]).toInt();
        if (pid <= 1 || kill(pid, SIGSTOP)) return 1;
    }
    input->requestPointerButtonClick(QString(argv[3]) == "right" ? Qt::RightButton : Qt::LeftButton);
    wl_display_roundtrip(display);
    if (pid > 1) {
        QThread::msleep(3200);
        if (kill(pid, SIGCONT)) return 1;
        QThread::msleep(300);
    }
}
CPP

kwin_wayland --virtual --width 1000 --height 720 --socket "$WAYLAND_DISPLAY" \
    --no-kactivities --no-lockscreen &
kwin=$!
for attempt in {1..50}; do
    if wayland-info >/dev/null 2>&1; then break; fi
    sleep .1
done
cat > "$work/xdg-open" <<'EOF'
#!/bin/sh
[ "$#" -eq 1 ] || exit 1
XDG_RUNTIME_DIR=$(dirname "$0")
if [ -e "$XDG_RUNTIME_DIR/service" ]; then
    [ "$SYSTEMD_EXEC_PID" = "$$" ] || exit 1
fi
printf '%s\n' "$1" >> "$XDG_RUNTIME_DIR/opened"
if [ -e "$XDG_RUNTIME_DIR/simulate-failure" ]; then
    (sleep .2; touch "$XDG_RUNTIME_DIR/browser-failed") &
fi
exit 0
EOF
# Keep the launchers and handler lookup inside this test session.
cat > "$work/xdg-mime" <<'EOF'
#!/bin/sh
[ "$*" = "query default x-scheme-handler/https" ] || exit 1
if [ -e "$XDG_RUNTIME_DIR/chrome" ]; then
    echo com.google.Chrome.desktop
else
    echo other.desktop
fi
EOF
cat > "$work/findmnt" <<'EOF'
#!/bin/sh
[ "$1" = --mountpoint ] && [ "$2" = "$XDG_RUNTIME_DIR/doc" ] || exit 2
[ -e "$XDG_RUNTIME_DIR/mounted" ]
EOF
cat > "$work/flatpak" <<'EOF'
#!/bin/sh
work=$(dirname "$0")
if [ -e "$work/service" ]; then
    # The recorder must be the main process of a separate transient unit.
    [ "$SYSTEMD_EXEC_PID" = "$$" ] || exit 1
fi
printf '%s\n' "$@" >> "$work/flatpak-args"
EOF
chmod +x "$work/xdg-mime" "$work/findmnt" "$work/flatpak"
cat > "$work/gio" <<'EOF'
#!/bin/sh
touch "$(dirname "$0")/fallback"
exit 1
EOF
chmod +x "$work/xdg-open" "$work/gio"
ln -s gio "$work/sensible-browser"

if [[ ${2:-} == --redraw ]]; then
    case ${3:-} in
        popup) args=(--no-layer-shell); pos=(130 45); render=render_desktop_controls ;;
        layer|dismiss) args=(); pos=(766 381); render=render_desktop ;;
        *) echo 'Expected --redraw popup, layer or dismiss' >&2; exit 1 ;;
    esac
    # Stop on the first draw after dismissal, with A still on screen.
    cat > "$work/redraw.gdb" <<EOF
set pagination off
set confirm off
set debuginfod enabled off
set env WAYLAND_DEBUG 1
break pet_render::Renderer::$render
commands
silent
python
import gdb, os, time
if os.path.exists("$work/dismissing") and not os.path.exists("$work/resume"):
    alerts = str(gdb.parse_and_eval("scene.alerts"))
    if "First" not in alerts and ("$3" == "dismiss" or "Second" in alerts):
        open("$work/paused", "w").close()
        for _ in range(1000):
            if os.path.exists("$work/resume"):
                break
            time.sleep(.01)
end
continue
end
run
EOF
    PATH="$work:$PATH" rust-gdb -nx -q -batch -x "$work/redraw.gdb" \
        --args target/debug/pet-desktop "${args[@]}" --scale 1 --no-state \
        --no-sound --listen 127.0.0.1:0 >"$work/app" 2>"$work/protocol" &
    pet=$!
    for attempt in {1..100}; do
        if grep -q 'alert API at' "$work/app"; then break; fi
        sleep .1
    done
    api=$(awk '/alert API at/ {print $NF}' "$work/app")
    if [[ $3 == dismiss ]]; then
        asleep='.pet | .asleep and .last_action == "sleep" and .xp == 1'
        curl -fsS -X POST "$api/v1/interact/sleep" | jq -e "$asleep"
    fi
    curl -fsS -H 'Content-Type: application/json' -d '{"title":"First"}' \
        "$api/v1/alerts" >/dev/null
    if [[ $3 != dismiss ]]; then
        curl -fsS -H 'Content-Type: application/json' \
            -d '{"title":"Second","url":"https://example.invalid/second"}' \
            "$api/v1/alerts" >/dev/null
    fi
    "$work/click" "${pos[@]}" left redraw &
    pointer=$!
    sleep .8
    touch "$work/dismissing"
    curl -fsS -X POST "$api/v1/alerts/dismiss" | jq -e '.ok'
    wait "$pointer"
    touch "$work/resume"
    sleep .6
    grep -q 'wl_pointer@.*\.button' "$work/protocol"
    test ! -e "$work/opened"
    if [[ $3 == dismiss ]]; then
        curl -fsS "$api/v1/pet" | jq -e "$asleep"
        # Fresh click at the centre of the resting layer surface.
        "$work/click" 836 570 left
        sleep .3
        curl -fsS "$api/v1/pet" | jq -e \
            '.pet | .asleep == false and .last_action == "cuddle" and .xp == 3'
    else
        curl -fsS "$api/v1/alerts" | jq -e '.alerts | map(.title) == ["Second"]'
        "$work/click" "${pos[@]}" left
        sleep .3
        test "$(cat "$work/opened")" = 'https://example.invalid/second'
    fi
    curl -fsS "$api/v1/alerts" | jq -e '.alerts == []'
    exit
fi

desktop=("$PWD/target/debug/pet-desktop" --scale 1 --state "$work/pet.json" --listen 127.0.0.1:0)
if [[ ${2:-} == --pause-audio ]]; then
    # Block ALSA setup until the test opens the FIFO for reading.
    mkfifo "$work/chime.raw"
    export ALSA_CONFIG_PATH="$work/asound.conf" PET_SOUND=1 PET_SOUND_VOLUME=1
    echo "pcm.!default { type file slave.pcm { type null } file \"$work/chime.raw\" format raw }" \
        > "$ALSA_CONFIG_PATH"
else
    desktop+=(--no-layer-shell --no-sound)
fi
if [[ ${2:-} == --service ]]; then
    touch "$work/service"
    properties=()
    while IFS= read -r setting; do
        properties+=("--property=$setting")
    done < <(sed -n '/^NoNewPrivileges=/,/^UMask=/p' contrib/pet-desktop.user.service)
    DBUS_SESSION_BUS_ADDRESS="$manager_bus" systemd-run --user --wait --pipe --collect \
        --expand-environment=no "${properties[@]}" --setenv="PATH=$work:$PATH" \
        --setenv=WAYLAND_DEBUG=1 --setenv=WAYLAND_DISPLAY --setenv=XDG_RUNTIME_DIR \
        --setenv=XDG_CONFIG_HOME --setenv=DBUS_SESSION_BUS_ADDRESS \
        /bin/sh -c 'echo $$ > "$XDG_RUNTIME_DIR/pid"; exec "$@"' sh "${desktop[@]}" \
        >"$work/app" 2>"$work/protocol" &
    runner=$!
    for attempt in {1..50}; do
        if [[ -s "$work/pid" ]]; then break; fi
        sleep .1
    done
    pet=$(cat "$work/pid")
else
    PATH="$work:$PATH" WAYLAND_DEBUG=1 "${desktop[@]}" >"$work/app" 2>"$work/protocol" &
    runner=$!
    pet=$runner
fi

wait_for_resting_pet() {
    for attempt in {1..50}; do
        if awk '
            /get_popup\(/ { popups++ }
            /xdg_popup@.*\.destroy\(/ { popups-- }
            /create_buffer\(/ { resting = /, 280, 252, 1120,/ }
            END { exit !(resting && popups == 0) }
        ' "$work/protocol"; then
            return
        fi
        sleep .1
    done
    echo 'Expected a resting 280×252 pet' >&2
    return 1
}

choose_menu_row() {
    "$work/click" 140 126 right
    sleep .4
    "$work/click" 140 "$1" left
    sleep .4
}

toggle_alerts() {
    # The bottom three rows stay put when Retry last link appears.
    choose_menu_row 282
}

wait_for_resting_pet || { tail "$work/protocol"; exit 1; }
api=$(awk '/alert API at/ {print $NF}' "$work/app")
if [[ ${2:-} == --pause-audio ]]; then
    toggle_layer_alerts() {
        "$work/click" 836 570 right
        sleep .4
        "$work/click" 836 618 left
        sleep .4
    }
    capture_chime() {
        for attempt in {1..30}; do
            if [[ -s "$work/chime.raw" ]]; then
                mv "$work/chime.raw" "$work/$1.raw"
                return
            fi
            sleep .1
        done
        echo "Missing chime for $1" >&2
        return 1
    }
    curl -fsS -d 'title=Slow' "$api/v1/alerts" >/dev/null
    sleep .6
    toggle_layer_alerts
    wait_for_resting_pet
    timeout 5 cat "$work/chime.raw" >"$work/paused.raw"
    if [[ -s "$work/paused.raw" ]]; then
        echo 'A chime played after pausing during ALSA setup' >&2
        exit 1
    fi

    # Subsequent opens write a regular file. Only resuming may create it.
    rm "$work/chime.raw"
    curl -fsS -d 'title=Pending&severity=error&ttl_seconds=1' "$api/v1/alerts" >/dev/null
    curl -fsS -d 'title=Last&severity=success' "$api/v1/alerts" >/dev/null
    sleep 1.5
    test ! -e "$work/chime.raw"
    curl -fsS "$api/v1/alerts" | jq -e '.alerts | map(.title) == ["Slow", "Pending", "Last"]'
    toggle_layer_alerts
    capture_chime Slow
    # Both dismissal and natural expiry should advance to a distinct chime.
    curl -fsS -X POST "$api/v1/alerts/dismiss" | jq -e '.ok'
    capture_chime Pending
    capture_chime Last
    curl -fsS "$api/v1/alerts" | jq -e '.alerts | map(.title) == ["Last"]'
    if cmp -s "$work/Slow.raw" "$work/Pending.raw" ||
        cmp -s "$work/Pending.raw" "$work/Last.raw" ||
        cmp -s "$work/Slow.raw" "$work/Last.raw"; then
        echo 'Expected a different chime for each pending severity' >&2
        exit 1
    fi

    # Pause the resumed ringtone and wait past the repeat interval.
    toggle_layer_alerts
    wait_for_resting_pet
    rm -f "$work/chime.raw"
    sleep 1.5
    test ! -e "$work/chime.raw"
    exit
fi

# Pause a visible bubble, then queue two alerts with equal lifetimes.
# The original must still be first after waiting longer than all three TTLs.
curl -fsS -H 'Content-Type: application/json' -d '{"title":"First","ttl_seconds":4}' \
    "$api/v1/alerts" >/dev/null
sleep .6
toggle_alerts
wait_for_resting_pet
curl -fsS -d 'title=Second&ttl_seconds=3' "$api/v1/alerts" >/dev/null
curl -fsS -H 'Content-Type: application/json' \
    -d '{"title":"Build finished","body":"Passed","ttl_seconds":3}' \
    "$api/v1/alerts" >/dev/null
sleep 4.2
wait_for_resting_pet
curl -fsS "$api/v1/alerts" | jq -e '.alerts | map(.title) == ["First", "Second", "Build finished"]'
curl -fsS "$api/v1/alerts/history" | jq -e '.alerts == []'
toggle_alerts
"$work/click" 130 45 left
sleep .6
curl -fsS "$api/v1/alerts/history" | jq -e '.alerts[0] | .title == "First" and .dismissed_at_ms != null'
curl -fsS "$api/v1/alerts" | jq -e '.alerts | map(.title) == ["Second", "Build finished"]'
# Let the second expire naturally. The third must still get its own turn.
sleep 3
curl -fsS "$api/v1/alerts/history" | jq -e '.alerts[1] | .title == "Second" and .dismissed_at_ms == null'
spectacle -b -n -f -o "$work/alert.png"
tesseract "$work/alert.png" "$work/text" --psm 11
grep -F 'Build finished' "$work/text.txt"
grep -F 'Passed' "$work/text.txt"
"$work/click" 130 45 left
sleep .3
curl -fsS "$api/v1/alerts" | jq -e '.alerts == []'
wait_for_resting_pet

curl -fsS -H 'Content-Type: application/json' -d '{"title":"First","ttl_seconds":3}' \
    "$api/v1/alerts" >/dev/null
curl -fsS -H 'Content-Type: application/json' \
    -d '{"title":"Second","url":"https://example.invalid/second","ttl_seconds":30}' \
    "$api/v1/alerts" >/dev/null
sleep .6
buttons=$(grep -c 'wl_pointer@.*\.button' "$work/protocol")
"$work/click" 130 45 left "$pet"
sleep .3
test "$(grep -c 'wl_pointer@.*\.button' "$work/protocol")" -gt "$buttons"
test ! -e "$work/opened"
curl -fsS "$api/v1/alerts" | jq -e '.alerts | map(.title) == ["Second"]'
"$work/click" 130 45 left
sleep .3
test "$(cat "$work/opened")" = 'https://example.invalid/second'
test ! -e "$work/flatpak-args"
wait_for_resting_pet

# The source comment comes from the URL field even when the message contains another link.
rm "$work/opened"
touch "$work/simulate-failure"
check_handoff() {
    for attempt in {1..50}; do
        if [[ -e "$work/browser-failed" ]]; then break; fi
        sleep .1
    done
    rm "$work/browser-failed"
    printf '%s\n' "$location" >> "$work/expected"
    cmp "$work/expected" "$work/opened"
    test ! -e "$work/fallback"
    curl -fsS "$api/v1/alerts" | jq -e --argjson queued "$queued" '.alerts == [$queued]'
}
location='https://forge.example/o/r/issues/32?a=$USER&b=%20#issuecomment-30521'
click_review_alert() {
    jq -n --arg location "$location" \
        '{source:"forge-bot",title:"Review",severity:"warning",ttl_seconds:30,
          body:"o/r\n\nPlease review https://example.invalid/other",url:$location}' |
        curl -fsS -H 'Content-Type: application/json' -d @- "$api/v1/alerts" >/dev/null
    curl -fsS -H 'Content-Type: application/json' \
        -d '{"title":"Queued","url":"https://example.invalid/queued","ttl_seconds":30}' \
        "$api/v1/alerts" >/dev/null
    queued=$(curl -fsS "$api/v1/alerts" | jq -ce '.alerts[] | select(.title == "Queued")')
    sleep .6
    "$work/click" 130 45 left
}
click_review_alert
check_handoff
history=$(curl -fsS "$api/v1/alerts/history")
jq -e --arg location "$location" '.alerts[-1].url == $location' <<< "$history"

choose_menu_row 80  # Retry last link
check_handoff
test "$(curl -fsS "$api/v1/alerts/history")" = "$history"

# With all eleven rows present, pausing must leave the queued link intact.
# Dismiss all should clear both it and a new arrival without opening either.
toggle_alerts
wait_for_resting_pet
pending=$(curl -fsS -H 'Content-Type: application/json' \
    -d '{"title":"Paused","url":"https://example.invalid/paused"}' "$api/v1/alerts" |
    jq -er '.alert.id')
curl -fsS "$api/v1/alerts" | jq -e --argjson queued "$queued" --arg pending "$pending" \
    '[.alerts[].id] == [$queued.id, $pending]'
choose_menu_row 307  # Dismiss all alerts
wait_for_resting_pet
curl -fsS "$api/v1/alerts/history" | jq -e --argjson queued "$queued" --arg pending "$pending" \
    '.alerts[-2:] | map(.id) == [$queued.id, $pending] and all(.dismissed_at_ms != null)'
toggle_alerts
wait_for_resting_pet
curl -fsS "$api/v1/alerts" | jq -e '.alerts == []'
cmp "$work/expected" "$work/opened"

# With the Chrome portal missing, the first click must reach Chrome directly.
# Restoring the mount switches an explicit retry back to the desktop opener.
rm "$work/opened" "$work/simulate-failure"
touch "$work/chrome"
click_review_alert
sleep .4
printf '%s\n' run --no-documents-portal com.google.Chrome "$location" > "$work/expected"
cmp "$work/expected" "$work/flatpak-args"
test ! -e "$work/opened"
history=$(curl -fsS "$api/v1/alerts/history")
jq -e --arg location "$location" '.alerts[-1].url == $location' <<< "$history"
curl -fsS "$api/v1/alerts" | jq -e --argjson queued "$queued" '.alerts == [$queued]'

touch "$work/mounted"
choose_menu_row 80  # Retry last link
cmp "$work/expected" "$work/flatpak-args"
printf '%s\n' "$location" | cmp - "$work/opened"
test ! -e "$work/fallback"
test "$(curl -fsS "$api/v1/alerts/history")" = "$history"
curl -fsS "$api/v1/alerts" | jq -e --argjson queued "$queued" '.alerts == [$queued]'
curl -fsS -X POST "$api/v1/alerts/dismiss" | jq -e '.ok'
wait_for_resting_pet

choose_menu_row 107  # Feed
curl -fsS "$api/v1/pet" | jq -e '.pet.last_action == "feed"'
wait_for_resting_pet

# An ordinary service stop should persist even before the first checkpoint.
kill -TERM "$pet"
wait "$runner"
pet=
jq -e '.last_action == "feed"' "$work/pet.json"
