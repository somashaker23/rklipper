//! Integration tests for the native X11 path, run against a real (virtual)
//! X server in CI (`xvfb-run`). They exercise the actual protocol: selection
//! ownership transfers, a grabbed hotkey triggered through XTEST, and
//! window positioning — no GNOME Shell involved.

#![cfg(feature = "x11")]

use std::sync::mpsc;
use std::time::Duration;

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
    SelectionRequestEvent, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Skip cleanly when no X server is reachable (plain `cargo test`).
fn require_display() -> bool {
    match std::env::var("DISPLAY") {
        Ok(d) if !d.is_empty() => true,
        _ => {
            eprintln!("skipping X11 test: DISPLAY not set");
            false
        }
    }
}

fn intern(conn: &RustConnection, name: &[u8]) -> u32 {
    conn.intern_atom(false, name)
        .expect("intern atom")
        .reply()
        .expect("intern atom reply")
        .atom
}

/// Act as a clipboard source: answer every selection request for the given
/// window with `content` (UTF8_STRING) or a TARGETS listing.
fn serve_selection_requests(
    conn: &RustConnection,
    content: &'static [u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let targets = intern(conn, b"TARGETS");
    let utf8 = intern(conn, b"UTF8_STRING");
    loop {
        if let Event::SelectionRequest(req) = conn.wait_for_event()? {
            let SelectionRequestEvent {
                requestor,
                selection,
                target,
                property,
                ..
            } = req;
            if target == targets {
                conn.change_property32(
                    PropMode::REPLACE,
                    requestor,
                    property,
                    AtomEnum::ATOM,
                    &[utf8],
                )?;
            } else {
                conn.change_property8(PropMode::REPLACE, requestor, property, utf8, content)?;
            }
            conn.send_event(
                false,
                requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: x11rb::CURRENT_TIME,
                    requestor,
                    selection,
                    target,
                    property,
                },
            )?;
            conn.flush()?;
        }
    }
}

#[test]
fn clipboard_watch_records_selection_text() {
    if !require_display() {
        return;
    }
    let (tx, rx) = mpsc::channel::<String>();
    let watcher = std::thread::spawn(move || {
        if let Err(err) = rklipper_app::x11_native::watch_loop_with(move |text| {
            let _ = tx.send(text);
        }) {
            eprintln!("[watcher] loop failed: {err}");
        }
    });

    // Give the watcher time to register for XFixes events; an ownership
    // change that happens before registration would be missed.
    std::thread::sleep(Duration::from_millis(500));

    // Selection events are delivered per-connection, so the window that owns
    // the CLIPBOARD and the loop that serves read requests must live on the
    // same connection. Take ownership and serve on one thread.
    let source = std::thread::spawn(move || {
        let (conn, _) = x11rb::connect(None).expect("connect in selection source");
        let clip = intern(&conn, b"CLIPBOARD");
        let owner = conn.generate_id().expect("window id");
        let root = conn.setup().roots[0].root;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            owner,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .expect("create owner window");
        conn.set_selection_owner(owner, clip, x11rb::CURRENT_TIME)
            .expect("take CLIPBOARD ownership");
        conn.flush().expect("flush");
        let _ = serve_selection_requests(&conn, b"native x11 works");
    });

    // Let the watcher select for XFixes events and the source take
    // ownership before asserting.
    let text = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("watcher should record the new clipboard text");
    assert_eq!(text, "native x11 works");

    // The watch and source loops run forever; detach them.
    drop(watcher);
    drop(source);
}

#[test]
fn hotkey_grab_reports_pointer_position() {
    if !require_display() {
        return;
    }
    if std::process::Command::new("which")
        .arg("xdotool")
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(true)
    {
        eprintln!("skipping hotkey test: xdotool not installed");
        return;
    }

    let (tx, rx) = mpsc::channel::<(i32, i32)>();
    let hotkey = std::thread::spawn(move || {
        let _ = rklipper_app::x11_native::hotkey_loop_with(move |x, y| {
            let _ = tx.send((x, y));
        });
    });

    // Let the grab register before synthesising the key press.
    std::thread::sleep(Duration::from_millis(500));

    let status = std::process::Command::new("xdotool")
        .args(["key", "super+v"])
        .status()
        .expect("spawn xdotool");
    assert!(status.success(), "xdotool failed");

    let (x, y) = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("hotkey press should report the pointer position");

    // The reported position must match what an independent query sees.
    let (conn, _) = x11rb::connect(None).expect("connect to X server");
    let root = conn.setup().roots[0].root;
    let ptr = conn
        .query_pointer(root)
        .expect("query pointer")
        .reply()
        .expect("query pointer reply");
    assert_eq!((x, y), (i32::from(ptr.root_x), i32::from(ptr.root_y)));

    drop(hotkey);
}

#[test]
fn position_popup_moves_window_and_clamps() {
    if !require_display() {
        return;
    }
    let (conn, _) = x11rb::connect(None).expect("connect to X server");
    let root = conn.setup().roots[0].root;

    // Clean slate: remove leftovers from earlier runs so the mover can only
    // find the window this test creates.
    destroy_rklipper_windows(&conn, root, 0);

    // A stand-in popup window carrying the rklipper WM_CLASS.
    let win = conn.generate_id().expect("window id");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        0,
        0,
        480,
        440,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )
    .expect("create popup stand-in");
    conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"rklipper\0rklipper\0",
    )
    .expect("set WM_CLASS");
    conn.map_window(win).expect("map window");
    conn.flush().expect("flush");
    eprintln!("[pos-test] stand-in win={win}");

    // Forensics: list every rklipper-class window on this server.
    list_rklipper_windows(&conn, root, 0);

    let screen = &conn.setup().roots[0];
    let (screen_w, screen_h) = (
        i32::from(screen.width_in_pixels),
        i32::from(screen.height_in_pixels),
    );

    // Expected position per the clamp rules (top-left monitor at 0,0): keep
    // the request unless it crosses the right/bottom edge, then pin to the
    // edge or — on screens smaller than the popup — to the origin. The CI
    // workspace step runs on xvfb-run's small default screen, so expectations
    // must be computed, not hardcoded.
    let expected = |req_x: i32, req_y: i32| -> (i32, i32) {
        let mut x = req_x;
        let mut y = req_y;
        if x + 480 > screen_w {
            x = screen_w - 480;
        }
        if y + 440 > screen_h {
            y = screen_h - 440;
        }
        if x < 0 {
            x = 0;
        }
        if y < 0 {
            y = 0;
        }
        (x, y)
    };
    // The mover issues its ConfigureWindow on a *different* X connection,
    // and the server gives no ordering guarantee across clients — so poll
    // until the geometry settles instead of asserting immediately. The poll
    // still fails the test if the window never reaches the expected spot.
    let wait_geometry = |want: (i32, i32)| -> (i32, i32) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let geo = conn
                .get_geometry(win)
                .expect("get geometry")
                .reply()
                .expect("get geometry reply");
            let current = (i32::from(geo.x), i32::from(geo.y));
            if current == want || std::time::Instant::now() > deadline {
                return current;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // Free-space request on a large screen: exactly where asked.
    rklipper_app::x11_native::position_popup(600, 500, 480, 440);
    assert_eq!(wait_geometry(expected(600, 500)), expected(600, 500));

    // Corner request: clamped inside the screen.
    rklipper_app::x11_native::position_popup(screen_w - 20, screen_h - 20, 480, 440);
    assert_eq!(
        wait_geometry(expected(screen_w - 20, screen_h - 20)),
        expected(screen_w - 20, screen_h - 20)
    );

    conn.destroy_window(win).ok();
}

/// Forensic helper: print XID + map state of every rklipper-class window.
fn list_rklipper_windows(conn: &RustConnection, window: u32, depth: u8) {
    if depth > 4 {
        return;
    }
    let tree = match conn.query_tree(window) {
        Ok(c) => match c.reply() {
            Ok(r) => r,
            Err(_) => return,
        },
        Err(_) => return,
    };
    for child in tree.children {
        let class = conn
            .get_property(false, child, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)
            .ok()
            .and_then(|r| r.reply().ok())
            .map(|r| String::from_utf8_lossy(&r.value).to_string())
            .unwrap_or_default();
        if class.contains("rklipper") {
            let state = conn
                .get_window_attributes(child)
                .ok()
                .and_then(|a| a.reply().ok())
                .map(|a| format!("{:?}", a.map_state))
                .unwrap_or_else(|| "unknown".into());
            eprintln!("[pos-test] class-window {child} map={state} class={class:?}");
        }
        list_rklipper_windows(conn, child, depth + 1);
    }
}

/// Recursively destroy every window carrying the rklipper WM_CLASS.
fn destroy_rklipper_windows(conn: &RustConnection, window: u32, depth: u8) {
    if depth > 4 {
        return;
    }
    let tree = match conn.query_tree(window) {
        Ok(cookie) => match cookie.reply() {
            Ok(reply) => reply,
            Err(_) => return,
        },
        Err(_) => return,
    };
    for child in tree.children {
        let is_class = conn
            .get_property(false, child, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)
            .ok()
            .and_then(|r| r.reply().ok())
            .map(|r| r.value.split(|b| *b == 0).any(|part| part == b"rklipper"))
            .unwrap_or(false);
        if is_class {
            conn.destroy_window(child).ok();
            continue;
        }
        destroy_rklipper_windows(conn, child, depth + 1);
    }
}

/// The daemon reports an X11 session when DISPLAY is set and Wayland is not.
/// Env vars are process-global and tests run in parallel, so DISPLAY is left
/// untouched (only session-type variables are cycled and restored).
#[test]
fn session_detection() {
    let xdg = std::env::var("XDG_SESSION_TYPE").ok();
    let wl = std::env::var("WAYLAND_DISPLAY").ok();

    std::env::set_var("XDG_SESSION_TYPE", "x11");
    assert!(rklipper_app::x11_native::session_is_x11());

    std::env::set_var("XDG_SESSION_TYPE", "wayland");
    assert!(!rklipper_app::x11_native::session_is_x11());

    std::env::remove_var("XDG_SESSION_TYPE");
    match &wl {
        // Wayland present → not a plain X11 session, whatever DISPLAY says.
        Some(v) => std::env::set_var("WAYLAND_DISPLAY", v),
        None => std::env::set_var("WAYLAND_DISPLAY", "wayland-0"),
    }
    assert!(!rklipper_app::x11_native::session_is_x11());

    std::env::remove_var("WAYLAND_DISPLAY");
    // DISPLAY must be set for the inference branch; tests always run under
    // an X server here, so it is.
    if std::env::var("DISPLAY")
        .map(|d| !d.is_empty())
        .unwrap_or(false)
    {
        assert!(rklipper_app::x11_native::session_is_x11());
    }

    // Restore whatever the harness had set.
    match xdg {
        Some(v) => std::env::set_var("XDG_SESSION_TYPE", v),
        None => std::env::remove_var("XDG_SESSION_TYPE"),
    }
    match wl {
        Some(v) => std::env::set_var("WAYLAND_DISPLAY", v),
        None => std::env::remove_var("WAYLAND_DISPLAY"),
    }
}
