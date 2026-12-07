//! Integration tests for the `org.rklipper.Manager` D-Bus interface.
//!
//! These tests require a session bus and are therefore run with:
//!
//! ```sh
//! dbus-run-session -- cargo test -p rklipper-app --no-default-features
//! ```
//!
//! (in CI wrapped in `xvfb-run -a dbus-run-session -- cargo test --workspace`).
//!
//! The client side uses raw `call_method` invocations — not a generated
//! proxy — so the exact member names and signatures the GNOME Shell
//! extension relies on are verified.

use std::sync::Arc;

use rklipper_app::dbus_service::{self, DbusEntry, PopupState};
use rklipper_core::{Actions, Store};
use zbus::zvariant::{DynamicType, Type};
use zbus::Connection;

const PATH: &str = "/org/rklipper/Manager";
const IFACE: &str = "org.rklipper.Manager";

struct Fixture {
    conn: Connection,
    bus_name: String,
    state: Arc<PopupState>,
}

async fn setup(suffix: &str) -> Fixture {
    let store = Store::open_in_memory().expect("in-memory store");
    let actions = Arc::new(Actions::with_defaults().expect("default rules"));
    let state = Arc::new(PopupState::default());
    let hook = dbus_service::recording_hook(Arc::clone(&state));
    let bus_name = format!("org.rklipper.Test.{suffix}");
    let conn = dbus_service::serve(store, actions, hook, &bus_name)
        .await
        .expect("serve on session bus");
    Fixture {
        conn,
        bus_name,
        state,
    }
}

async fn call<B>(f: &Fixture, member: &str, body: &B) -> zbus::Result<Arc<zbus::Message>>
where
    B: serde::ser::Serialize + DynamicType,
{
    f.conn
        .call_method(Some(f.bus_name.as_str()), PATH, Some(IFACE), member, body)
        .await
}

/// Deserialize a typed reply body.
fn reply_body<T>(reply: &zbus::Message) -> T
where
    T: serde::de::DeserializeOwned + Type,
{
    reply.body().expect("reply body deserializes")
}

#[tokio::test]
async fn record_then_get_history_roundtrip() {
    let f = setup("History").await;

    call(&f, "RecordEntry", &("hello world", "text/plain"))
        .await
        .expect("RecordEntry");
    call(&f, "RecordEntry", &("second entry", "text/plain"))
        .await
        .expect("RecordEntry");
    // Duplicate text must deduplicate, not append.
    call(&f, "RecordEntry", &("hello world", "text/plain"))
        .await
        .expect("RecordEntry");

    let reply = call(&f, "GetHistory", &("", 10u32))
        .await
        .expect("GetHistory");
    let entries: Vec<DbusEntry> = reply_body(&reply);

    assert_eq!(entries.len(), 2, "duplicates collapse into one row");
    assert_eq!(
        entries[0].text, "hello world",
        "re-copied entry moves to top"
    );
    assert_eq!(entries[1].text, "second entry");
    assert!(entries.iter().all(|e| e.mime == "text/plain"));
    assert!(entries.iter().all(|e| !e.pinned));
    assert!(entries.iter().all(|e| e.timestamp > 0));
}

#[tokio::test]
async fn get_history_filters_and_limits() {
    let f = setup("Filter").await;

    for text in ["alpha", "beta", "alphabet soup"] {
        call(&f, "RecordEntry", &(text, "text/plain"))
            .await
            .expect("RecordEntry");
    }

    let reply = call(&f, "GetHistory", &("alp", 10u32))
        .await
        .expect("GetHistory");
    let entries: Vec<DbusEntry> = reply_body(&reply);
    assert_eq!(entries.len(), 2, "substring filter matches both alphas");
    assert_eq!(entries[0].text, "alphabet soup", "newest first");
    assert_eq!(entries[1].text, "alpha");

    let reply = call(&f, "GetHistory", &("", 1u32))
        .await
        .expect("GetHistory");
    let entries: Vec<DbusEntry> = reply_body(&reply);
    assert_eq!(entries.len(), 1, "limit is respected");
    assert_eq!(entries[0].text, "alphabet soup");
}

#[tokio::test]
async fn select_entry_returns_text_and_rejects_unknown_id() {
    let f = setup("Select").await;

    call(&f, "RecordEntry", &("pick me", "text/plain"))
        .await
        .expect("RecordEntry");
    let reply = call(&f, "GetHistory", &("", 1u32))
        .await
        .expect("GetHistory");
    let entries: Vec<DbusEntry> = reply_body(&reply);
    let id = entries[0].id;

    let reply = call(&f, "SelectEntry", &id).await.expect("SelectEntry");
    let text: String = reply_body(&reply);
    assert_eq!(text, "pick me");

    let err = call(&f, "SelectEntry", &(9_999i64))
        .await
        .expect_err("unknown id must produce a D-Bus error");
    assert!(
        format!("{err}").contains("not found"),
        "error should mention the missing entry: {err}"
    );
}

#[tokio::test]
async fn record_entry_ignores_empty_text() {
    let f = setup("Empty").await;

    call(&f, "RecordEntry", &("", "text/plain"))
        .await
        .expect("RecordEntry accepts but ignores empty text");

    let reply = call(&f, "GetHistory", &("", 10u32))
        .await
        .expect("GetHistory");
    let entries: Vec<DbusEntry> = reply_body(&reply);
    assert!(entries.is_empty(), "empty text must not be recorded");
}

#[tokio::test]
async fn show_at_cursor_records_requested_position() {
    let f = setup("Show").await;

    call(&f, "ShowAtCursor", &(1234i32, -567i32))
        .await
        .expect("ShowAtCursor");

    assert_eq!(f.state.last(), (1234, -567));
}

#[tokio::test]
async fn get_actions_matches_regex_rules() {
    let f = setup("Actions").await;

    let reply = call(&f, "GetActions", &("https://example.com/docs",))
        .await
        .expect("GetActions");
    let actions: Vec<(String, String)> = reply_body(&reply);

    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].0, "Open URL in browser");
    assert_eq!(actions[0].1, "xdg-open https://example.com/docs");
}

/// `rklipper --show` end to end: the subprocess reads the X11 pointer, calls
/// `ShowAtCursor` on the well-known bus name and the daemon records the
/// position. Skipped when a real daemon already owns `org.rklipper` (dev
/// machines) — the well-known name cannot be claimed twice.
#[tokio::test]
async fn show_flag_reports_cursor_position_to_daemon() {
    let probe = zbus::Connection::session().await.expect("session bus");
    let owned: bool = probe
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &dbus_service::BUS_NAME,
        )
        .await
        .expect("NameHasOwner")
        .body()
        .expect("bool body");
    if owned {
        eprintln!(
            "skipping: a real rklipper daemon owns {}",
            dbus_service::BUS_NAME
        );
        return;
    }
    drop(probe);

    let store = Store::open_in_memory().expect("in-memory store");
    let actions = Arc::new(Actions::with_defaults().expect("default rules"));
    let state = Arc::new(PopupState::default());
    let hook = dbus_service::recording_hook(Arc::clone(&state));
    let conn = dbus_service::serve(store, actions, hook, dbus_service::BUS_NAME)
        .await
        .expect("serve under the well-known name");

    // With xdotool available, verify the whole chain (X11 pointer query →
    // D-Bus call → daemon state): read the live pointer position and expect
    // `--show` to report exactly that. (No warping first — Xephyr, unlike
    // Xvfb, does not honour `XWarpPointer`.)
    let pointer: Option<(i32, i32)> = std::process::Command::new("xdotool")
        .args(["getmouselocation", "--shell"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            let field = |key: &str| {
                text.lines()
                    .find(|line| line.starts_with(key))
                    .and_then(|line| line[key.len()..].parse::<i32>().ok())
            };
            field("X=").zip(field("Y="))
        });

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_rklipper"))
        .arg("--show")
        .output()
        .expect("spawn rklipper --show");
    assert!(
        out.status.success(),
        "--show failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    if let Some((x, y)) = pointer {
        assert_eq!(
            state.last(),
            (x, y),
            "daemon should receive the queried cursor position"
        );
    }
    drop(conn);
}
