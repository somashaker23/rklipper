# rklipper

A fast, KDE **Klipper**-inspired clipboard manager for **GNOME 42+**
(Ubuntu 22.04 LTS, Wayland and X11) written entirely in **Rust**. On X11 the
daemon is fully self-contained — no GNOME Shell extension required; on Wayland
a minimal extension bridge does the three things compositor-privileged code
must do there (clipboard watch, global key, cursor positioning).

![CI](https://github.com/somashaker23/rklipper/actions/workflows/ci.yml/badge.svg)

![rklipper popup showing clipboard history and the "Open URL in browser" regex
action](docs/screenshot.png)

## Features

- **History popup** — `<Super>v` opens a borderless GTK4 popup anchored at the
  mouse cursor (clamped to the monitor, never off-screen).
- **Instant search** — type to filter; the search bar is auto-focused on open.
- **Keyboard-first** — `Up`/`Down` navigate (even while the search bar is
  focused), `Enter` copies, pastes into the field you came from and closes
  (Windows Win+V behaviour; the entry stays on the clipboard),
  `Escape` dismisses, `Super+v` again closes the popup, `Delete` removes an
  entry, `Ctrl+P` toggles pin.
- **Klipper-style regex actions** — copied URLs, e-mail addresses and file
  paths offer matching shell commands (e.g. *Open URL in browser*) in an
  action bar. Rules are configurable via TOML.
- **Deduplication** — re-copying text moves it to the top of the history
  (pins preserved), exactly like Klipper.
- **Pinned entries** — never pruned, always sorted first.
- **SQLite persistence** — history survives reboots (`rusqlite`, bundled).
- **Native on X11** — the daemon itself watches the clipboard (`XFixes`),
  grabs `<Super>v` (`XGrabKey`) and positions the popup (`XMoveWindow` +
  `XRandR` monitor clamping) via the pure-Rust `x11rb` client. No extension;
  under GNOME the hotkey is additionally registered as a desktop keybinding
  (`rklipper --show`) since Mutter mediates key delivery there.
- **Wayland support** — the compositor restricts clipboard access, pointer
  position and window placement to in-compositor code, so a minimal GNOME
  Shell bridge covers exactly those three jobs there.

## Architecture

```
┌───────────────────────┐   D-Bus (session)   ┌──────────────────────────┐
│  GNOME Shell 42+      │ ──────────────────► │  rklipper daemon (Rust)  │
│  extension            │  RecordEntry        │                          │
│  ┌─────────────────┐  │  ShowAtCursor(x,y)  │  crates/rklipper-app     │
│  │ clipboard watch │  │ ──────────────────► │   ├─ org.rklipper.Manager│
│  │ <Super>v hook   │  │  (moves window to   │   ├─ GTK4 popup (search, │
│  │ panel indicator │  │   cursor, clamped)  │   │   keyboard, actions)  │
│  └─────────────────┘  │                     │   └─ zbus D-Bus server   │
└───────────────────────┘                     │  crates/rklipper-core    │
                                              │   ├─ SQLite store        │
                                              │   ├─ dedup / pin / prune │
                                              │   ├─ regex actions       │
                                              │   └─ monitor clamping    │
                                              └──────────────────────────┘
```

- **`crates/rklipper-core`** — pure Rust library, no GUI dependencies, fully
  headless-testable: SQLite storage, deduplication, search, the regex action
  engine and popup clamping math.
- **`crates/rklipper-app`** — the daemon: `org.rklipper.Manager` D-Bus
  interface (`zbus`), the GTK4 popup (`gtk4`, built against GTK 4.6), and the
  native X11 engine (`x11rb`): clipboard watch, global hotkey and popup
  positioning — all covered by integration tests against a virtual X server.
- **`gnome-extension/rklipper@local`** — GNOME Shell 42+ bridge used on
  Wayland only: clipboard monitoring (`Meta.Selection` + `St.Clipboard`),
  `<Super>v` keybinding, top-bar indicator and cursor-accurate window
  positioning via `global.get_pointer()` + `window-created`.

### D-Bus interface

Service `org.rklipper`, object `/org/rklipper/Manager`, interface
`org.rklipper.Manager`:

| Method                          | Description                                        |
| ------------------------------- | -------------------------------------------------- |
| `RecordEntry(text: s, mime: s)` | Record clipboard text (empty text ignored)         |
| `ShowAtCursor(x: i, y: i)`      | Show the popup anchored near `(x, y)`              |
| `GetHistory(query: s, limit: u) → a(...)` | Filtered history, pinned first           |
| `SelectEntry(id: x) → s`        | Return the text of an entry                        |
| `GetActions(text: s) → a(ss)`   | Regex action commands with `%s` substituted        |

## Installation

**One command** — downloads the latest release, no Rust toolchain needed
(requires Ubuntu 22.04+ with GNOME Shell 42+, `curl` and `systemd`):

```sh
curl -fsSL https://raw.githubusercontent.com/somashaker23/rklipper/main/install.sh | bash
```

This installs everything user-local (no sudo):

- `~/.local/bin/rklipper`
- the `rklipper.service` systemd **user** unit (enabled + started)
- on **Wayland** sessions, the GNOME Shell extension to
  `~/.local/share/gnome-shell/extensions/` (enabled) — log out/in once if it
  is not yet active. On **X11** sessions the extension is skipped entirely;
  the daemon does everything natively and registers `<Super>v` as a GNOME
  custom keybinding (`rklipper --show`, your existing shortcuts are kept).

### The `<Super>v` hotkey on X11

GNOME routes key delivery through Mutter, so on X11 the installer binds
`<Super>v` through the desktop's own settings (a gsettings custom keybinding
spawning `rklipper --show`, which reads the cursor and asks the daemon to pop
up there) — the same route KDE's Klipper takes through KDE's shortcut
settings. The daemon additionally holds a raw `XGrabKey` on `<Super>v`, which
serves as the hotkey on non-GNOME X11 sessions (i3, XFCE, …). The installer
also removes `<Super>v` from GNOME's built-in notification-list binding
(`toggle-message-tray`, which ships as `<Super>v` + `<Super>m` and would
otherwise swallow the combo — shell-internal bindings win over custom ones);
the notification list stays on `<Super>m` and via the clock. To change the
combo, edit *Settings → Keyboard → Custom Shortcuts → rklipper*.

### From source

```sh
git clone https://github.com/somashaker23/rklipper
cd rklipper
./install.sh              # builds with cargo (needs Rust via rustup)
./install.sh --source     # same, explicit
./install.sh --skip-build # install a previously built ./target/release/rklipper
```

Outside a checkout, `./install.sh` (or the piped one-liner) falls back to
downloading the latest release tarball from GitHub Releases.

## Configuration

`~/.config/rklipper/config.toml`:

```toml
max_history = 1000

[[actions]]
description = "Open URL in browser"
pattern = '^https?://\S+$'
command = "xdg-open %s"
```

`%s` in a command is replaced with the copied text when the action runs.
The default rules cover URLs, e-mail addresses and absolute file paths;
defining `[[actions]]` entries replaces the defaults.

## Development

```sh
# headless unit tests (core)
cargo test -p rklipper-core

# D-Bus integration tests (needs dbus-run-session, ships with dbus-x11)
xvfb-run -a dbus-run-session -- cargo test --workspace

# lint gates (same as CI)
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

CI runs on `ubuntu-22.04` and executes formatting, clippy, the full test
suite under `xvfb-run -a dbus-run-session`, GNOME extension syntax checks
and a release build artifact.

## License

GPL-3.0-or-later
