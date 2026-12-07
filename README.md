# rklipper

A fast, KDE **Klipper**-inspired clipboard manager for **GNOME 42+**
(Ubuntu 22.04 LTS, Wayland and X11) written in **Rust**, with a minimal GNOME
Shell extension bridge so the popup opens at the exact mouse cursor position.

![CI](https://github.com/somashaker23/rklipper/actions/workflows/ci.yml/badge.svg)

![rklipper popup showing clipboard history and the "Open URL in browser" regex
action](docs/screenshot.png)

## Features

- **History popup** — `<Super>v` opens a borderless GTK4 popup anchored at the
  mouse cursor (clamped to the monitor, never off-screen).
- **Instant search** — type to filter; the search bar is auto-focused on open.
- **Keyboard-first** — `Up`/`Down` navigate, `Enter` copies & closes,
  `Escape` dismisses, `Delete` removes an entry, `Ctrl+P` toggles pin.
- **Klipper-style regex actions** — copied URLs, e-mail addresses and file
  paths offer matching shell commands (e.g. *Open URL in browser*) in an
  action bar. Rules are configurable via TOML.
- **Deduplication** — re-copying text moves it to the top of the history
  (pins preserved), exactly like Klipper.
- **Pinned entries** — never pruned, always sorted first.
- **SQLite persistence** — history survives reboots (`rusqlite`, bundled).
- **Wayland + X11** — the shell extension positions the window from the
  compositor side, where clients can't.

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
  interface (`zbus`) plus the GTK4 popup (`gtk4`, built against GTK 4.6).
- **`gnome-extension/rklipper@local`** — GNOME Shell 42+ bridge: clipboard
  monitoring (`Meta.Selection` + `St.Clipboard`), `<Super>v` keybinding,
  top-bar indicator and cursor-accurate window positioning via
  `global.get_pointer()` + `window-created`.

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
- the GNOME Shell extension to `~/.local/share/gnome-shell/extensions/` (enabled)

Log out/in (or `Alt+F2`, `r` on X11) if the extension is not yet active, then
press `<Super>v`.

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
