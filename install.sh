#!/usr/bin/env bash
# rklipper installer — builds the release binary, installs it to
# ~/.local/bin, sets up the systemd user service and enables the
# GNOME Shell extension bridge.
#
# Usage: ./install.sh [--skip-build]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
EXT_SRC="$SCRIPT_DIR/gnome-extension/rklipper@local"
EXT_DST="$HOME/.local/share/gnome-shell/extensions/rklipper@local"
BIN_DST="$HOME/.local/bin/rklipper"
SERVICE_DST="$HOME/.config/systemd/user/rklipper.service"

say() { printf '\033[1;32m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

command -v cargo >/dev/null 2>&1 || die "cargo not found — install Rust via https://rustup.rs first"

# 1. Build -------------------------------------------------------------------

if [[ "${1:-}" != "--skip-build" ]]; then
    say "Building rklipper (release)…"
    (cd "$SCRIPT_DIR" && cargo build --release --package rklipper-app)
else
    say "Skipping build (--skip-build)"
fi

# 2. Binary ------------------------------------------------------------------

say "Installing binary to $BIN_DST"
mkdir -p "$HOME/.local/bin"
install -m 755 "$SCRIPT_DIR/target/release/rklipper" "$BIN_DST"

# 3. systemd user service ------------------------------------------------------

say "Installing systemd user service"
mkdir -p "$HOME/.config/systemd/user"
install -m 644 "$SCRIPT_DIR/packaging/rklipper.service" "$SERVICE_DST"
systemctl --user daemon-reload
systemctl --user enable --now rklipper.service

# 4. GNOME Shell extension ------------------------------------------------------

if [[ -d "$EXT_SRC" ]]; then
    say "Installing GNOME Shell extension to $EXT_DST"
    mkdir -p "$EXT_DST"
    cp -r "$EXT_SRC/." "$EXT_DST/"

    # Compile the extension's GSettings schema.
    if command -v glib-compile-schemas >/dev/null 2>&1; then
        glib-compile-schemas "$EXT_DST/schemas/"
    else
        say "warning: glib-compile-schemas not found; schema left uncompiled"
    fi

    if command -v gnome-extensions >/dev/null 2>&1; then
        gnome-extensions enable "rklipper@local" || true
        say "Extension enabled — log out/in or Alt+F2 'r' (X11) if it is not active yet"
    else
        say "gnome-extensions not found; install the extension manually if desired"
    fi
fi

say "Done. rklipper is running as a systemd user service; press <Super>v to open the popup."
