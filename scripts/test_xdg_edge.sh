#!/usr/bin/env bash
# Run from the repository root after cargo build -p pet-desktop.
# Requires KWin, Spectacle, KWayland development files, a C++ compiler,
# pkg-config, wayland-info, dbus-run-session, curl, jq and English Tesseract.
set -euo pipefail

if [[ ${1:-} != --session ]]; then
    exec dbus-run-session -- bash "$0" --session
fi

work=$(mktemp -d)
pet=
kwin=
cleanup() {
    if [[ -n ${pet:-} ]]; then kill "$pet" 2>/dev/null || true; fi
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
#include <QPointF>
#include <QThread>
#include <wayland-client.h>

int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    auto display = wl_display_connect(nullptr);
    if (!display || argc != 4) return 1;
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
    input->requestPointerButtonClick(QString(argv[3]) == "right" ? Qt::RightButton : Qt::LeftButton);
    wl_display_roundtrip(display);
}
CPP

kwin_wayland --virtual --width 1000 --height 720 --socket "$WAYLAND_DISPLAY" \
    --no-kactivities --no-lockscreen &
kwin=$!
for attempt in {1..50}; do
    if wayland-info >/dev/null 2>&1; then break; fi
    sleep .1
done
WAYLAND_DEBUG=1 target/debug/pet-desktop --no-layer-shell --scale 1 --no-state \
    --no-sound --listen 127.0.0.1:0 >"$work/app" 2>"$work/protocol" &
pet=$!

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

wait_for_resting_pet
api=$(awk '/alert API at/ {print $NF}' "$work/app")
curl -fsS -H 'Content-Type: application/json' -d '{"title":"Build finished","body":"Passed"}' \
    "$api/v1/alerts" >/dev/null
sleep .6
spectacle -b -n -f -o "$work/alert.png"
tesseract "$work/alert.png" "$work/text" --psm 11
grep -F 'Build finished' "$work/text.txt"
grep -F 'Passed' "$work/text.txt"
"$work/click" 130 45 left
sleep .3
curl -fsS "$api/v1/alerts" | jq -e '.alerts == []'
wait_for_resting_pet

"$work/click" 140 126 right
sleep .4
"$work/click" 140 107 left
sleep .3
curl -fsS "$api/v1/pet" | jq -e '.pet.last_action == "feed"'
wait_for_resting_pet
