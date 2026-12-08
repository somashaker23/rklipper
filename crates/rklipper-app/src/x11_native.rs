//! Native X11 support: clipboard watching, global hotkey, popup positioning.
//!
//! On a plain X11 session the daemon needs no GNOME Shell extension at all:
//! it watches the clipboard itself (`XFixes` selection events), grabs the
//! global `<Super>v` hotkey (`XGrabKey`) and positions its popup window
//! (`XMoveWindow`) clamped to the monitor the cursor is on (`XRandR`).
//! Everything here talks X11 through `x11rb`, a pure-Rust client library.
//!
//! On Wayland sessions none of this can work (the compositor restricts
//! clipboard access, pointer position and window placement), so callers gate
//! on [`session_is_x11`] and let the shell extension take over there.

use std::sync::Arc;
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xfixes::{ConnectionExt as XFixesConnectionExt, SelectionEventMask};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageData, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _,
    CreateWindowAux, EventMask, GrabMode, InputFocus, MapState, ModMask, StackMode, Window,
    WindowClass, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
};
use x11rb::protocol::xtest;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::CURRENT_TIME;

use rklipper_core::geometry::{clamp_to_monitor, MonitorRect};
use rklipper_core::Store;

/// Timeout for single selection-transfer round trips.
const SELECTION_TIMEOUT: Duration = Duration::from_secs(2);
/// How long [`position_popup`] waits for the popup window to appear after
/// `present()` — GTK maps the window on the next frame of the main loop.
const POSITION_TOTAL_WAIT: Duration = Duration::from_secs(2);
const POSITION_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How long [`position_popup`] keeps trying to hand the popup keyboard
/// focus after it maps (Mutter applies focus decisions asynchronously).
const FOCUS_TOTAL_WAIT: Duration = Duration::from_millis(800);

/// The X keysym for `v` (`XK_v`), and `Super_L` (`XK_Super_L`) if needed.
const KEYSYM_V: u32 = 0x0076;
/// The X keysym for the left `Control` modifier, used by the paste path.
const KEYSYM_CONTROL_L: u32 = 0xffe3;
/// `Mod4`/Super bit in the key event state (`ModMask::M4` as raw bits;
/// the field is private so the value is spelled out).
const MOD_SUPER: u16 = 1 << 6;

/// True when the session is plain X11 (no Wayland compositor in the way).
///
/// On X11 the daemon can do everything natively; on Wayland the shell
/// extension still handles clipboard watching and pointer positioning.
pub fn session_is_x11() -> bool {
    match std::env::var("XDG_SESSION_TYPE").as_deref() {
        Ok("x11") => true,
        Ok("wayland") => false,
        // Session type unknown (e.g. tests, some WMs): infer from the env.
        _ => {
            let has_display = std::env::var("DISPLAY")
                .map(|d| !d.is_empty())
                .unwrap_or(false);
            let has_wayland = std::env::var("WAYLAND_DISPLAY")
                .map(|d| !d.is_empty())
                .unwrap_or(false);
            has_display && !has_wayland
        }
    }
}

/// Spawn a thread that records every new CLIPBOARD text into `store`.
pub fn spawn_watch(store: Store) {
    std::thread::Builder::new()
        .name("rklipper-x11-watch".into())
        .spawn(move || {
            if let Err(err) = watch_loop_with(|text| {
                if let Err(err) = store.record(&text, "text/plain") {
                    eprintln!("rklipper: could not record clipboard: {err}");
                }
            }) {
                eprintln!("rklipper: X11 clipboard watch stopped: {err}");
            }
        })
        .expect("spawn X11 clipboard watch thread");
}

/// Spawn a thread that grabs `<Super>v` globally and reports the pointer
/// position through `show` whenever it is pressed.
pub fn spawn_hotkey(show: Arc<dyn Fn(i32, i32) + Send + Sync>) {
    std::thread::Builder::new()
        .name("rklipper-x11-hotkey".into())
        .spawn(move || {
            if let Err(err) = hotkey_loop_with(&*show) {
                eprintln!("rklipper: X11 hotkey stopped: {err}");
            }
        })
        .expect("spawn X11 hotkey thread");
}

/// Move the rklipper popup window (found by `WM_CLASS`) to the clamped
/// cursor position. Safe to call right after `present()` — it polls briefly
/// for the window to be created and gives up quietly after 2 seconds.
pub fn position_popup(x: i32, y: i32, popup_w: i32, popup_h: i32) {
    if let Err(err) = position_popup_inner(x, y, popup_w, popup_h) {
        eprintln!("rklipper: X11 popup positioning failed: {err}");
    }
}

// ---------------------------------------------------------------------------
// Clipboard watch
// ---------------------------------------------------------------------------

/// Watch the CLIPBOARD selection forever, reporting every new text.
pub fn watch_loop_with(mut on_text: impl FnMut(String)) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;

    let clip = intern(&conn, b"CLIPBOARD")?;
    let watcher = conn.generate_id()?;
    create_blank_window(&conn, watcher, root)?;
    // The server only delivers XFixes events to clients that negotiated a
    // version at least once; without this the watch silently never fires.
    conn.xfixes_query_version(5, 0)?;
    conn.xfixes_select_selection_input(
        watcher,
        clip,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE,
    )?;
    conn.flush()?;

    loop {
        match conn.wait_for_event()? {
            // Any ownership change means new content may be available; read
            // it and let the caller deduplicate.
            Event::XfixesSelectionNotify(ev) if ev.selection == clip => {
                if let Some(text) = read_selection_text(&conn, screen, clip) {
                    if !text.is_empty() {
                        on_text(text);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Read the current CLIPBOARD text off the server, or `None` when the
/// selection is empty, non-text, or uses the incremental transfer protocol
/// (rare for text; deliberately unsupported).
fn read_selection_text(conn: &RustConnection, screen: usize, selection: u32) -> Option<String> {
    let root = conn.setup().roots[screen].root;
    let utf8 = intern(conn, b"UTF8_STRING").ok()?;
    let prop = intern(conn, b"RKLIPPER_SEL").ok()?;

    let requestor = conn.generate_id().ok()?;
    create_blank_window(conn, requestor, root).ok()?;

    let read = |prop: u32| -> Option<Vec<u8>> {
        conn.convert_selection(requestor, selection, utf8, prop, CURRENT_TIME)
            .ok()?;
        // x11rb buffers requests; without an explicit flush the conversion
        // request would sit in the write buffer and the reply never come.
        conn.flush().ok()?;
        let deadline = Instant::now() + SELECTION_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            // No blocking wait with timeout exists on the Connection trait,
            // so poll and sleep out the remainder of the deadline.
            let Some(event) = conn.poll_for_event().ok()? else {
                std::thread::sleep(Duration::from_millis(5).min(remaining));
                continue;
            };
            match event {
                Event::SelectionNotify(ev) if ev.requestor == requestor => {
                    let reply = conn
                        .get_property(true, requestor, prop, AtomEnum::ANY, 0, u32::MAX / 4)
                        .ok()?
                        .reply()
                        .ok()?;
                    // type NONE = the owner refused the conversion (e.g. an
                    // image is on the clipboard instead of text).
                    if reply.type_ == 0 || reply.value.is_empty() {
                        return None;
                    }
                    return Some(reply.value);
                }
                _ => continue,
            }
        }
    };

    let bytes = read(prop)?;
    conn.destroy_window(requestor).ok()?;
    conn.flush().ok()?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

// ---------------------------------------------------------------------------
// Global hotkey
// ---------------------------------------------------------------------------

/// Grab `<Super>v` on the root window and report pointer positions.
pub fn hotkey_loop_with(show: impl Fn(i32, i32)) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;

    let Some(keycode) = keysym_keycode(&conn, KEYSYM_V)? else {
        return Err("keyboard mapping has no 'v' keysym".into());
    };

    // Grab in combination with NumLock/CapsLock so the hotkey works with
    // either locked on. Failure usually means another program holds the
    // grab; the extension path remains available in that case.
    let extra_mods = [
        ModMask::from(0u16),
        ModMask::M2,
        ModMask::LOCK,
        ModMask::M2 | ModMask::LOCK,
    ];
    for extra in extra_mods {
        if let Err(err) = conn.grab_key(
            false,
            root,
            ModMask::M4 | extra,
            keycode,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        ) {
            eprintln!("rklipper: could not grab <Super>v ({extra:?}): {err}");
        }
    }
    conn.flush()?;

    // X auto-repeat floods KeyPress events while <Super>v is held; without a
    // debounce each repeat would toggle the popup. No human re-presses the
    // hotkey within 180 ms, repeats arrive every ~30 ms.
    let mut last_press = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    loop {
        match conn.wait_for_event()? {
            Event::KeyPress(ev) if ev.detail == keycode && u16::from(ev.state) & MOD_SUPER != 0 => {
                let now = Instant::now();
                if now.duration_since(last_press) < Duration::from_millis(180) {
                    continue;
                }
                last_press = now;
                let (x, y) = pointer_position(&conn, screen)?;
                show(x, y);
            }
            _ => {}
        }
    }
}

/// Current pointer position in root-window (global) coordinates.
fn pointer_position(
    conn: &RustConnection,
    screen: usize,
) -> Result<(i32, i32), Box<dyn std::error::Error>> {
    let root = conn.setup().roots[screen].root;
    let reply = conn.query_pointer(root)?.reply()?;
    Ok((i32::from(reply.root_x), i32::from(reply.root_y)))
}

/// Pointer position for one-shot clients (the `--show` flag): opens its own
/// connection, reads the cursor coordinates and disconnects.
pub fn cursor_position() -> Result<(i32, i32), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    pointer_position(&conn, screen)
}

/// Map an X keysym to a key code using the server's keyboard mapping.
fn keysym_keycode(
    conn: &RustConnection,
    keysym: u32,
) -> Result<Option<u8>, Box<dyn std::error::Error>> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let max = setup.max_keycode;
    if max < min {
        return Ok(None);
    }
    let count = u8::try_from(u16::from(max) - u16::from(min) + 1)?;
    let reply = conn.get_keyboard_mapping(min, count)?.reply()?;
    Ok(keycode_from_mapping(
        min,
        reply.keysyms_per_keycode as usize,
        &reply.keysyms,
        keysym,
    ))
}

/// Pure lookup over a `GetKeyboardMapping` reply: keycodes start at
/// `min_keycode`, each occupying `per_keycode` consecutive keysyms.
fn keycode_from_mapping(
    min_keycode: u8,
    per_keycode: usize,
    keysyms: &[u32],
    want: u32,
) -> Option<u8> {
    if per_keycode == 0 {
        return None;
    }
    for (index, group) in keysyms.chunks(per_keycode).enumerate() {
        if group.contains(&want) {
            return min_keycode.checked_add(index as u8);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Popup positioning
// ---------------------------------------------------------------------------

fn position_popup_inner(
    x: i32,
    y: i32,
    popup_w: i32,
    popup_h: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;

    // GTK maps the popup on its next main-loop iteration, so poll briefly.
    let deadline = Instant::now() + POSITION_TOTAL_WAIT;
    let window = loop {
        if let Some(win) = find_window_by_class(&conn, b"rklipper")? {
            break win;
        }
        if Instant::now() > deadline {
            return Err("popup window not found".into());
        }
        std::thread::sleep(POSITION_POLL_INTERVAL);
    };

    let monitors = monitors(&conn, screen)?;
    // Clamp against the monitor the cursor is on; when the pointer sits
    // outside every monitor (edge pixel, or odd RandR data) fall back to the
    // first monitor so the popup still ends up clamped on-screen.
    let mon = monitors
        .iter()
        .copied()
        .find(|m| x >= m.x && x < m.x + m.width && y >= m.y && y < m.y + m.height)
        .or_else(|| monitors.first().copied())
        .unwrap_or(MonitorRect::new(0, 0, popup_w.max(1), popup_h.max(1)));
    let (cx, cy) = clamp_to_monitor(x, y, popup_w, popup_h, mon);

    // `.check()` waits for the server's reply, so a failed configure is
    // reported instead of being silently dropped with the connection — and
    // the move is guaranteed applied once this returns.
    if let Err(err) = conn
        .configure_window(window, &ConfigureWindowAux::new().x(cx).y(cy))?
        .check()
    {
        return Err(format!("configure_window failed: {err:?}").into());
    }

    // Raise + take keyboard focus. Mutter's focus-stealing prevention leaves
    // a freshly mapped popup unfocused — the user would otherwise need a
    // second press of the hotkey (or a click) before typing works. The EWMH
    // activation is the part that respects the WM: Mutter processes map
    // transactions asynchronously, so a bare `SetInputFocus` issued the
    // moment the window turns viewable is simply overridden by the WM's own
    // focus decision afterwards.
    let root = conn.setup().roots[screen].root;
    let deadline = Instant::now() + FOCUS_TOTAL_WAIT;
    let mut activated = false;
    loop {
        if conn.get_window_attributes(window)?.reply()?.map_state == MapState::VIEWABLE {
            conn.configure_window(
                window,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            )?
            .check()?;
            if !activated {
                activate_window(&conn, root, window)?;
                activated = true;
            }
            conn.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)?
                .check()?;
            if conn.get_input_focus()?.reply()?.focus == window {
                break;
            }
        }
        if Instant::now() > deadline {
            break;
        }
        std::thread::sleep(POSITION_POLL_INTERVAL);
    }
    Ok(())
}

/// Ask the window manager to raise and focus `win` the standards way: an
/// EWMH `_NET_ACTIVE_WINDOW` client message on the root window — the same
/// request pagers and `xdotool windowactivate` send, which Mutter honours
/// even for windows that just mapped.
fn activate_window(
    conn: &RustConnection,
    root: Window,
    win: Window,
) -> Result<(), Box<dyn std::error::Error>> {
    let net_active = intern(conn, b"_NET_ACTIVE_WINDOW")?;
    // data.l[0] = source indication (1 = application), l[1] = timestamp,
    // l[2] = the requestor's currently active window (none).
    let data = ClientMessageData::from([1u32, 0, 0, 0, 0]);
    let event = ClientMessageEvent::new(32, win, net_active, data);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )?;
    conn.flush()?;
    Ok(())
}

/// The X window that currently owns keyboard focus, or `None` when focus is
/// on the root window or nowhere (`None`), which nothing can be pasted into.
pub fn focused_window() -> Option<Window> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let focus = conn.get_input_focus().ok()?.reply().ok()?.focus;
    (focus != 0 && focus != root).then_some(focus)
}

/// True when `win` is one of the daemon's own windows (probe or popup), so a
/// captured paste target must not be used — pasting into the popup itself
/// would be nonsense.
pub fn window_is_rklipper(win: Window) -> bool {
    let (conn, _screen) = match x11rb::connect(None) {
        Ok(pair) => pair,
        Err(_) => return false,
    };
    let class = conn
        .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)
        .ok()
        .and_then(|r| r.reply().ok())
        .map(|r| r.value)
        .unwrap_or_default();
    class.split(|b| *b == 0).any(|part| part == b"rklipper")
}

/// Focus `target` again and synthesize `Ctrl+V` there via XTEST, so the
/// popup's Enter pastes the copied entry straight into the field the user
/// came from (Windows Win+V behaviour). Runs on its own thread: the popup
/// needs a beat to unmap and the clipboard ownership to settle first.
pub fn paste_to_window(target: Window) {
    std::thread::Builder::new()
        .name("rklipper-x11-paste".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            if let Err(err) = paste_to_window_inner(target) {
                eprintln!("rklipper: X11 paste failed: {err}");
            }
        })
        .ok();
}

fn paste_to_window_inner(target: Window) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;

    // Focus the target first — hiding the popup may not have restored
    // focus, and some apps ignore paste while unfocused. The EWMH activation
    // is the request the WM actually respects.
    activate_window(&conn, root, target)?;
    conn.set_input_focus(InputFocus::PARENT, target, CURRENT_TIME)?
        .check()?;

    let ctrl = keysym_keycode(&conn, KEYSYM_CONTROL_L)?
        .ok_or("keyboard mapping has no Control_L keysym")?;
    let v = keysym_keycode(&conn, KEYSYM_V)?.ok_or("keyboard mapping has no 'v' keysym")?;

    let press = |keycode: u8, down: bool| -> Result<(), Box<dyn std::error::Error>> {
        xtest::fake_input(
            &conn,
            if down {
                KEY_PRESS_EVENT
            } else {
                KEY_RELEASE_EVENT
            },
            keycode,
            0,
            root,
            0,
            0,
            0,
        )?
        .check()?;
        Ok(())
    };
    press(ctrl, true)?;
    press(v, true)?;
    press(v, false)?;
    press(ctrl, false)?;
    Ok(())
}

/// All monitor rectangles via XRandR, falling back to the root screen.
fn monitors(
    conn: &RustConnection,
    screen: usize,
) -> Result<Vec<MonitorRect>, Box<dyn std::error::Error>> {
    let root = conn.setup().roots[screen].root;
    let mut out = Vec::new();
    if let Ok(res) = conn.randr_get_screen_resources(root)?.reply() {
        for crtc in res.crtcs {
            if let Ok(info) = conn.randr_get_crtc_info(crtc, CURRENT_TIME)?.reply() {
                if info.width > 0 && info.height > 0 {
                    out.push(MonitorRect::new(
                        i32::from(info.x),
                        i32::from(info.y),
                        i32::from(info.width),
                        i32::from(info.height),
                    ));
                }
            }
        }
    }
    if out.is_empty() {
        let s = &conn.setup().roots[screen];
        out.push(MonitorRect::new(
            0,
            0,
            i32::from(s.width_in_pixels),
            i32::from(s.height_in_pixels),
        ));
    }
    Ok(out)
}

/// Depth-first search for a top-level window whose `WM_CLASS` contains the
/// given application class. Mapped windows are preferred: GTK apps also own
/// hidden helper windows with the same class, and the popup is the visible
/// one.
fn find_window_by_class(
    conn: &RustConnection,
    class: &[u8],
) -> Result<Option<Window>, Box<dyn std::error::Error>> {
    let root = conn.setup().roots[0].root; // same server, any root works
    let mut fallback = None;
    let found = find_window_by_class_below(conn, root, class, 0, &mut fallback)?;
    Ok(found.or(fallback))
}

fn find_window_by_class_below(
    conn: &RustConnection,
    window: Window,
    class: &[u8],
    depth: u8,
    fallback: &mut Option<Window>,
) -> Result<Option<Window>, Box<dyn std::error::Error>> {
    if depth > 4 {
        return Ok(None);
    }
    let tree = conn.query_tree(window)?.reply()?;
    for child in tree.children {
        let is_class = conn
            .get_property(false, child, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)
            .ok()
            .and_then(|r| r.reply().ok())
            // WM_CLASS is two NUL-terminated strings: instance \0 class \0.
            .map(|r| r.value.split(|b| *b == 0).any(|part| part == class))
            .unwrap_or(false);

        if is_class {
            // The popup is the visible rklipper window; hidden GTK helpers
            // share the class but are unmapped.
            let mapped = conn
                .get_window_attributes(child)
                .ok()
                .and_then(|a| a.reply().ok())
                .map(|a| a.map_state == x11rb::protocol::xproto::MapState::VIEWABLE)
                .unwrap_or(false);
            if mapped {
                return Ok(Some(child));
            }
            if fallback.is_none() {
                *fallback = Some(child);
            }
        }

        if let Some(found) = find_window_by_class_below(conn, child, class, depth + 1, fallback)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Small X11 helpers
// ---------------------------------------------------------------------------

fn intern(conn: &RustConnection, name: &[u8]) -> Result<u32, Box<dyn std::error::Error>> {
    Ok(conn.intern_atom(false, name)?.reply()?.atom)
}

fn create_blank_window(
    conn: &RustConnection,
    window: Window,
    parent: Window,
) -> Result<(), Box<dyn std::error::Error>> {
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        parent,
        -1,
        -1,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::keycode_from_mapping;

    #[test]
    fn keycode_lookup_finds_keysym() {
        // Three keycodes starting at 8, two columns each; 'v' (0x76) in the
        // second keycode's second column.
        let keysyms = [0x61, 0x41, 0x76, 0x56, 0x78, 0x58];
        assert_eq!(keycode_from_mapping(8, 2, &keysyms, 0x76), Some(9));
        assert_eq!(keycode_from_mapping(8, 2, &keysyms, 0x58), Some(10));
        assert_eq!(keycode_from_mapping(8, 2, &keysyms, 0x1234), None);
    }

    #[test]
    fn keycode_lookup_handles_degenerate_mappings() {
        assert_eq!(keycode_from_mapping(8, 0, &[0x76], 0x76), None);
        assert_eq!(keycode_from_mapping(8, 2, &[], 0x76), None);
    }
}
