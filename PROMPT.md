# Goal
Build `rklipper`, a fast, KDE Klipper-inspired clipboard manager for GNOME 42+ (targeting Ubuntu 22.04 LTS, supporting both Wayland and X11) written in Rust, paired with a minimal GNOME Shell extension bridge so the popup opens at the exact mouse cursor coordinates. Set up a complete GitHub repository structure with automated GitHub Actions CI tests.

# Architecture Requirements
1. **Rust Backend & GTK4 UI (`crates/rklipper-app` & `crates/rklipper-core`)**:
   - `rklipper-core`: Pure Rust library (no GUI dependencies so it can be tested headlessly in CI) handling:
     - SQLite persistence (`rusqlite` with `bundled` feature) for text, MIME types, timestamps, and pinned status.
     - Deduplication (move existing entry to top on re-copy).
     - Configurable max history size and search filtering.
     - Klipper-style Regex Actions engine (`regex` crate): match copied text against user rules (e.g., URLs, file paths, JSON) and return available shell commands.
     - Monitor-bounds clamping math (`clamp_to_monitor(cursor_x, cursor_y, popup_w, popup_h, mon_rect)`) to ensure the popup never renders off-screen.
   - `rklipper-app`:
     - D-Bus server (`zbus`) exposing `org.rklipper.Manager` with methods:
       - `RecordEntry(text: String, mime: String)`
       - `ShowAtCursor(x: i32, y: i32)`
       - `GetHistory(query: String, limit: u32) -> Vec<Entry>`
       - `SelectEntry(id: i64)`
     - GTK4 (`gtk4`) borderless, always-on-top popup window with:
       - Instant search bar (`GtkSearchEntry`) auto-focused on open.
       - Keyboard navigation (`Up`/`Down` arrows, `Enter` to copy & close, `Escape` to dismiss, `Pin` toggle, `Delete` entry).
       - Klipper Action bar when the selected item matches a regex rule.

2. **GNOME Shell 42 Extension Bridge (`gnome-extension/rklipper@local`)**:
   - `metadata.json` supporting `"shell-version": ["42", "43", "44", "45", "46"]`.
   - `extension.js` (GNOME 42 GJS compatible):
     - Monitors clipboard changes via `St.Clipboard` / `Meta.Selection` and sends new text to `org.rklipper.Manager.RecordEntry` over D-Bus.
     - Registers global shortcut (`<Super>v`) and top-bar panel indicator.
     - On trigger, reads exact cursor location via `global.get_pointer()`, calls `ShowAtCursor(x, y)`, and hooks `global.display.connect('window-created', ...)` to position the `rklipper` window at the clamped `(x, y)` coordinates on both Wayland and X11.

3. **GitHub Actions CI (`.github/workflows/ci.yml`)**:
   - Trigger on `push` and `pull_request` to `main`.
   - Run on `ubuntu-22.04` (matching the target OS).
   - Install system dependencies: `libgtk-4-dev`, `libdbus-1-dev`, `pkg-config`, `xvfb`, `dbus-x11`, `gnome-shell`.
   - Execute:
     1. `cargo fmt --check`
     2. `cargo clippy --workspace --all-targets -- -D warnings`
     3. `xvfb-run -a dbus-run-session cargo test --workspace`
     4. Validate GNOME extension JSON/JS syntax (`gjs` or `node --check` / `jsonlint`).
     5. Build release binary (`cargo build --release`) and upload artifact.

# Iterative Execution Loop Instructions
Work through the milestones sequentially. After each step, run tests and fix any compiler or test errors before moving to the next milestone:

- **Iteration 1 (Workspace & Core Logic)**: Initialize Cargo workspace (`rklipper-core`, `rklipper-app`). Implement SQLite storage, deduplication, search, regex actions, and cursor screen-edge clamping in `rklipper-core`. Write comprehensive unit tests (`#[cfg(test)]`) covering every core function. Run `cargo test -p rklipper-core`.
- **Iteration 2 (D-Bus Service & IPC Tests)**: Implement the `zbus` D-Bus interface in `rklipper-app`. Write an integration test using `dbus-run-session` verifying `RecordEntry`, `GetHistory`, and `SelectEntry` over D-Bus.
- **Iteration 3 (GTK4 Cursor Popup UI)**: Build the GTK4 popup window with keyboard shortcuts, search filtering, pinning, and Klipper regex action triggers. Ensure it compiles cleanly against Ubuntu 22.04's GTK 4.6 API (`gtk4` crate version compatible with GTK 4.6).
- **Iteration 4 (GNOME 42 Extension & Install Script)**: Create `gnome-extension/rklipper@local/metadata.json`, `extension.js`, `stylesheet.css`, and an `install.sh` script that installs the binary to `~/.local/bin`, sets up a systemd user service (`rklipper.service`), and enables the GNOME extension.
- **Iteration 5 (GitHub Actions & Final Verification)**: Create `.github/workflows/ci.yml` and `README.md`. Run the full local test suite (`cargo fmt --check`, `cargo clippy`, `xvfb-run -a dbus-run-session cargo test --workspace`).

# Completion Criteria
Output `<promise>RKLIPPER_COMPLETE</promise>` ONLY when:
1. All workspace unit and integration tests pass under `xvfb-run -a dbus-run-session cargo test --workspace`.
2. `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
3. `.github/workflows/ci.yml`, `install.sh`, and the GNOME 42 extension files are complete and syntax-verified.

