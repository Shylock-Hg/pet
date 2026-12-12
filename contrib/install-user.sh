#!/usr/bin/env bash
#
# Install pet as a per-user systemd service. Run as the target user, not root:
#
#   cargo build --release -p petd -p pet-desktop -p petctl
#   ./contrib/install-user.sh              # headless petd (default)
#   ./contrib/install-user.sh desktop      # graphical pet-desktop
#
# The installer copies the selected binary to ~/.local/bin, installs the unit
# under ~/.config/systemd/user, creates an optional env-file template, and
# enables the service. Nothing is installed system-wide.
#
# Environment:
#   PREFIX       Install prefix       (default $HOME/.local)
#   BIN_SRC_DIR  Directory containing the release binaries
#                                     (default ../target/release)
#   START        1 to start now, 0 to only enable (default 1, except desktop
#                installs outside a graphical session)
#
# Stop/start with:
#   systemctl --user status petd
#   journalctl --user -u petd -f

set -euo pipefail

readonly SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly PROJECT_DIR="$(cd -- "$SCRIPT_DIR/.." && pwd)"
readonly PREFIX="${PREFIX:-$HOME/.local}"
readonly BIN_SRC_DIR="${BIN_SRC_DIR:-$PROJECT_DIR/target/release}"
readonly BIN_DIR="$PREFIX/bin"
readonly CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
readonly CONFIG_DIR="$CONFIG_HOME/pet"
readonly ENV_DST="$CONFIG_DIR/pet.env"
readonly UNIT_DIR="$CONFIG_HOME/systemd/user"

usage() {
    cat <<'EOF'
usage: ./contrib/install-user.sh [petd|desktop]

  petd      install the headless daemon unit (default)
  desktop   install the graphical desktop unit

Environment: PREFIX, BIN_SRC_DIR, START
EOF
}

mode="${1:-petd}"
case "$mode" in
    -h|--help|help)
        usage
        exit 0
        ;;
    petd|daemon)
        mode=petd
        binary=petd
        unit_src="$SCRIPT_DIR/petd.user.service"
        unit_name=petd.service
        service_name=petd
        other_unit=pet-desktop.service
        ;;
    desktop|pet-desktop)
        mode=desktop
        binary=pet-desktop
        unit_src="$SCRIPT_DIR/pet-desktop.user.service"
        unit_name=pet-desktop.service
        service_name=pet-desktop
        other_unit=petd.service
        ;;
    *)
        echo "Unknown mode '$mode'." >&2
        usage >&2
        exit 2
        ;;
esac

if (( EUID == 0 )); then
    echo "Do not run this installer as root: the service must run as your user." >&2
    exit 1
fi

if [[ "$CONFIG_HOME" != /* || "$CONFIG_HOME" == *$'\n'* || "$CONFIG_HOME" == *$'\r'* ]]; then
    echo "XDG_CONFIG_HOME must be an absolute, single-line path." >&2
    exit 1
fi

bin_src="$BIN_SRC_DIR/$binary"
if [[ ! -f "$bin_src" ]]; then
    echo "Missing $bin_src." >&2
    echo "Build it first: cargo build --release -p $binary" >&2
    exit 1
fi

for file in "$unit_src" "$SCRIPT_DIR/pet.env.example"; do
    if [[ ! -f "$file" ]]; then
        echo "Missing required file: $file" >&2
        exit 1
    fi
done

echo "Installing $binary to $BIN_DIR/$binary..."
install -Dm755 "$bin_src" "$BIN_DIR/$binary"

# petctl is useful for sending alerts to either service, so install it when it
# has been built alongside the selected binary.
if [[ -f "$BIN_SRC_DIR/petctl" ]]; then
    echo "Installing petctl to $BIN_DIR/petctl..."
    install -Dm755 "$BIN_SRC_DIR/petctl" "$BIN_DIR/petctl"
fi

if [[ ! -f "$ENV_DST" ]]; then
    echo "Installing env-file template to $ENV_DST (all values optional)..."
    install -Dm600 "$SCRIPT_DIR/pet.env.example" "$ENV_DST"
fi

echo "Installing systemd user unit to $UNIT_DIR/$unit_name..."
install -Dm644 "$unit_src" "$UNIT_DIR/$unit_name"

dropin_dir="$UNIT_DIR/$unit_name.d"
# The unit defaults to %h/.local/bin. If PREFIX points somewhere else, add a
# small drop-in rather than rewriting the packaged unit.
if [[ "$BIN_DIR" != "$HOME/.local/bin" ]]; then
    echo "Adding ExecStart drop-in for prefix $PREFIX..."
    install -d -m755 "$dropin_dir"
    cat > "$dropin_dir/exec-start.conf" <<EOF
[Service]
ExecStart=
ExecStart="$BIN_DIR/$binary"
EOF
fi

# The user manager may have a different XDG_CONFIG_HOME from this shell.
# EnvironmentFile takes the entire path, with literal percent signs doubled.
if [[ "$CONFIG_HOME" != "$HOME/.config" ]]; then
    install -d -m755 "$dropin_dir"
    cat > "$dropin_dir/pet-environment.conf" <<EOF
[Service]
EnvironmentFile=
EnvironmentFile=-${ENV_DST//%/%%}
EOF
fi

if [[ -z "${XDG_RUNTIME_DIR:-}" && -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]]; then
    cat >&2 <<EOF

Installed, but no user systemd session was found (XDG_RUNTIME_DIR is unset).
From a logged-in session, run:

    systemctl --user daemon-reload
    systemctl --user enable --now $service_name

EOF
    exit 0
fi

systemctl --user daemon-reload

# Starting both units is almost always a mistake: they share the same default
# loopback port (47831) and state file. Warn instead of silently disabling the
# other unit, because a user may deliberately use separate ports.
if systemctl --user --quiet is-enabled "$other_unit" >/dev/null 2>&1; then
    cat >&2 <<EOF
Warning: $other_unit is also enabled. petd and pet-desktop use the same default
port and state file; stop/disable one, or give them separate PET_LISTEN and
PET_STATE_FILE values before running both.
EOF
fi

start="${START:-1}"
if [[ "$mode" == "desktop" && -z "${WAYLAND_DISPLAY:-}" && -z "${DISPLAY:-}" ]]; then
    start=0
    echo "No graphical display detected; enabling pet-desktop without starting it."
fi

if [[ "$start" == "1" ]]; then
    systemctl --user enable --now "$unit_name"
else
    systemctl --user enable "$unit_name"
fi

cat <<EOF

Installed $service_name as a systemd user service (running as $USER).

Status:  systemctl --user status $service_name
Logs:    journalctl --user -u $service_name -f
Env:     $ENV_DST
Stop:    systemctl --user stop $service_name
Remove:  systemctl --user disable --now $service_name
         rm -f "$UNIT_DIR/$unit_name" "$BIN_DIR/$binary"

EOF
