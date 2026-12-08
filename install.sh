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
#   * Wayland: ~/.local/share/gnome-shell/extensions/rklipper@local (enabled)
#   * X11: a GNOME custom keybinding <Super>v → "rklipper --show"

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

# Register <Super>v as a GNOME custom keybinding running `rklipper --show`.
#
# On GNOME (even on X11) Mutter mediates key delivery through its own XInput2
# grab pipeline, so the desktop-level keybinding is the reliable way to get a
# global hotkey — the same route KDE's Klipper takes through KDE settings.
# The daemon's own XGrabKey stays in place for non-GNOME X11 sessions, where
# nothing else claims the combo. Existing custom keybindings (the user's own
# slots) are preserved; a slot registered by a previous rklipper install is
# updated in place.
register_keybinding() {
    local schema="org.gnome.settings-daemon.plugins.media-keys"
    local base="/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings"
    local cmd="$HOME/.local/bin/rklipper --show"

    command -v gsettings >/dev/null 2>&1 || {
        warn "gsettings not found — bind <Super>v manually (Settings → Keyboard) to: $cmd"
        return 0
    }
    if ! gsettings list-relocatable-schemas 2>/dev/null | grep -q "^${schema}\.custom-keybinding$"; then
        warn "GNOME custom-keybinding schema not found (not GNOME?) — the native X11 hotkey (<Super>v grab) is active instead"
        return 0
    fi

    local list
    list="$(gsettings get "$schema" custom-keybindings)"
    local entries=() entry slot="" idx=0 clash=""
    if [[ "$list" != "@as []" && "$list" != "[]" ]]; then
        mapfile -t entries < <(
            printf '%s\n' "$list" | sed "s/^@as //; s/^\[//; s/\]$//; s/', *'/\n/g; s/'//g" | sed '/^$/d'
        )
    fi

    for entry in "${entries[@]}"; do
        # Reuse our own slot from a previous install; flag other owners of <Super>v.
        if [[ "$(gsettings get "$schema.custom-keybinding:$entry" command 2>/dev/null)" == *rklipper*--show* ]]; then
            slot="$entry"
        elif [[ "$(gsettings get "$schema.custom-keybinding:$entry" binding 2>/dev/null)" == "'<Super>v'" ]]; then
            clash="$entry"
        fi
    done
    if [[ -n "$clash" ]]; then
        warn "another custom keybinding already uses <Super>v ($(gsettings get "$schema.custom-keybinding:$clash" command)) — leaving it alone; bind manually if desired"
        return 0
    fi

    if [[ -z "$slot" ]]; then
        while [[ " ${entries[*]-} " == *" $base/custom$idx/"* ]]; do
            idx=$((idx + 1))
        done
        slot="$base/custom$idx/"
        entries+=("$slot")
    fi

    gsettings set "$schema.custom-keybinding:$slot" name "rklipper"
    gsettings set "$schema.custom-keybinding:$slot" command "$cmd"
    gsettings set "$schema.custom-keybinding:$slot" binding "<Super>v"
    local list_arg
    list_arg="$(printf "'%s', " "${entries[@]}")"
    gsettings set "$schema" custom-keybindings "[${list_arg%', '}]"
    say "Registered GNOME keybinding <Super>v → rklipper --show"
}

# Free <Super>v if GNOME Shell's notification list claims it. GNOME 42+ ships
# toggle-message-tray bound to ['<Super>v', '<Super>m'], and shell-internal
# bindings win over both gsd custom keybindings and extension keybindings —
# without this, the rklipper hotkey silently opens the notification list.
free_superv_binding() {
    command -v gsettings >/dev/null 2>&1 || return 0
    local keys
    keys="$(gsettings get org.gnome.shell.keybindings toggle-message-tray 2>/dev/null)" || return 0
    case "$keys" in *'<Super>v'*) ;; *) return 0 ;; esac

    local entries=()
    if [[ "$keys" != "@as []" && "$keys" != "[]" ]]; then
        mapfile -t entries < <(
            printf '%s\n' "$keys" |
                sed "s/^@as //; s/^\[//; s/\]$//; s/', *'/\n/g; s/'//g" |
                sed '/^$/d' | grep -vx '<Super>v'
        )
    fi

    local list_arg="@as []"
    if ((${#entries[@]} > 0)); then
        list_arg="$(printf "'%s', " "${entries[@]}")"
        list_arg="[${list_arg%', '}]"
        gsettings set org.gnome.shell.keybindings toggle-message-tray "$list_arg"
        say "Freed <Super>v from the GNOME notification list (it stays on ${entries[*]})"
    else
        gsettings set org.gnome.shell.keybindings toggle-message-tray "@as []"
        say "Freed <Super>v from the GNOME notification list (it had no other binding; the clock still opens it)"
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

    free_superv_binding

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
        say "Skipping GNOME Shell extension ($session session — the daemon watches the clipboard and positions the popup natively)"
        register_keybinding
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
