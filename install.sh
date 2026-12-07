#!/usr/bin/env bash
# rklipper universal installer.
#
# One-command install (no Rust toolchain required — downloads the latest
# release from GitHub):
#
#     curl -fsSL https://raw.githubusercontent.com/somashaker23/rklipper/main/install.sh | bash
#
# Inside a git checkout the script builds from source instead:
#
#     ./install.sh              # build (release) + install
#     ./install.sh --skip-build # install previously built ./target/release/rklipper
#     ./install.sh --source     # force building from source (clones if needed)
#
# What gets installed (all user-local, no sudo):
#   * ~/.local/bin/rklipper
#   * ~/.config/systemd/user/rklipper.service (enabled + started)
#   * ~/.local/share/gnome-shell/extensions/rklipper@local (enabled)

set -euo pipefail

REPO="somashaker23/rklipper"
ASSET="rklipper-linux-x86_64.tar.gz"
EXT_UUID="rklipper@local"

say() { printf '\033[1;32m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# Detect the session type: on plain X11 the daemon is fully native (no
# extension needed); on Wayland the shell extension bridges clipboard
# watching and popup positioning.
session_type() {
    if [[ -n "${XDG_SESSION_TYPE:-}" ]]; then
        printf '%s\n' "$XDG_SESSION_TYPE"
    elif [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
        printf 'wayland\n'
    elif [[ -n "${DISPLAY:-}" ]]; then
        printf 'x11\n'
    else
        printf 'unknown\n'
    fi
}

usage() {
    sed -n '2,20p' "${BASH_SOURCE[0]:-/dev/stdin}" | grep -E '^#( |$)' | sed 's/^# \{0,1\}//'
    exit 0
}

MODE="auto"
SKIP_BUILD=0
for arg in "$@"; do
    case "$arg" in
        --source) MODE="source" ;;
        --skip-build) SKIP_BUILD=1 ;;
        -h | --help) usage ;;
        *) die "unknown option: $arg (try --help)" ;;
    esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-.}" 2>/dev/null)" && pwd)"
in_repo() { [[ -f "$SCRIPT_DIR/Cargo.toml" && -d "$SCRIPT_DIR/crates" ]]; }

fetch() { # fetch <url> <output>
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$2" "$1"
    else
        die "need curl or wget to download files"
    fi
}

# Shared install steps: binary, systemd user service, GNOME extension.
install_artifacts() { # install_artifacts <bin> <service-file> <extension-dir>
    local bin="$1" service="$2" ext_src="$3"

    say "Installing binary to $HOME/.local/bin/rklipper"
    mkdir -p "$HOME/.local/bin"
    install -m 755 "$bin" "$HOME/.local/bin/rklipper"

    say "Installing systemd user service"
    mkdir -p "$HOME/.config/systemd/user"
    install -m 644 "$service" "$HOME/.config/systemd/user/rklipper.service"
    systemctl --user daemon-reload
    systemctl --user enable --now rklipper.service

    local session
    session="$(session_type)"
    if [[ "$session" == "wayland" ]]; then
        say "Installing GNOME Shell extension (Wayland session)"
        local ext_dst="$HOME/.local/share/gnome-shell/extensions/$EXT_UUID"
        mkdir -p "$ext_dst"
        cp -r "$ext_src/." "$ext_dst/"
        if command -v glib-compile-schemas >/dev/null 2>&1; then
            glib-compile-schemas "$ext_dst/schemas/"
        else
            warn "glib-compile-schemas not found; extension schema left uncompiled"
        fi

        if command -v gnome-extensions >/dev/null 2>&1; then
            gnome-extensions enable "$EXT_UUID" || warn "could not enable extension right now — log out/in and run: gnome-extensions enable $EXT_UUID"
        else
            warn "gnome-extensions not found; are you on GNOME?"
        fi
        say "Done. Press <Super>v to open the popup (may need a shell restart once: log out/in)."
    else
        say "Skipping GNOME Shell extension ($session session — the daemon watches the clipboard, grabs <Super>v and positions the popup natively)"
        say "Done. Press <Super>v to open the popup at your cursor — no extension needed."
    fi
}

# --- mode 1: build from a git checkout --------------------------------------

install_from_source() {
    if ! in_repo; then
        say "No checkout found — cloning $REPO to ~/.local/src/rklipper"
        command -v git >/dev/null 2>&1 || die "git not found and no release fallback requested"
        mkdir -p "$HOME/.local/src"
        git clone "https://github.com/$REPO.git" "$HOME/.local/src/rklipper"
        SCRIPT_DIR="$HOME/.local/src/rklipper"
    fi

    command -v cargo >/dev/null 2>&1 || die "cargo not found — install Rust via https://rustup.rs first (or use the release download mode)"

    if [[ "$SKIP_BUILD" -eq 0 ]]; then
        say "Building rklipper (release)…"
        (cd "$SCRIPT_DIR" && cargo build --release --package rklipper-app)
    else
        say "Skipping build (--skip-build)"
    fi

    [[ -f "$SCRIPT_DIR/target/release/rklipper" ]] || die "binary not found at $SCRIPT_DIR/target/release/rklipper"
    install_artifacts \
        "$SCRIPT_DIR/target/release/rklipper" \
        "$SCRIPT_DIR/packaging/rklipper.service" \
        "$SCRIPT_DIR/gnome-extension/$EXT_UUID"
}

# --- mode 2: download the latest release -------------------------------------

install_from_release() {
    local url="https://github.com/$REPO/releases/latest/download/$ASSET"
    # Global (not local) so the EXIT trap can still see it after the
    # function returns under `set -u`.
    RELEASE_TMP="$(mktemp -d)"
    trap 'rm -rf "$RELEASE_TMP"' EXIT

    say "Downloading latest release ($url)"
    fetch "$url" "$RELEASE_TMP/$ASSET"

    say "Extracting…"
    tar -xzf "$RELEASE_TMP/$ASSET" -C "$RELEASE_TMP"
    local src="$RELEASE_TMP/rklipper-linux-x86_64"
    [[ -x "$src/rklipper" ]] || die "downloaded archive is missing the rklipper binary"

    install_artifacts \
        "$src/rklipper" \
        "$src/rklipper.service" \
        "$src/gnome-extension/$EXT_UUID"
}

case "$MODE" in
    source) install_from_source ;;
    auto)
        if in_repo; then
            install_from_source
        else
            install_from_release
        fi
        ;;
esac
