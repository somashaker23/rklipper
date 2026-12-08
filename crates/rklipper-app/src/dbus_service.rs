//! `org.rklipper.Manager` D-Bus service.
//!
//! The manager owns the history [`Store`] and the compiled [`Actions`], and
//! exposes them over the session bus. The GNOME Shell extension talks to this
//! interface; the GTK4 popup subscribes to [`ShowAtCursor`] requests through
//! a show hook so the service stays usable without a GUI (headless mode).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use rklipper_core::{Actions, Entry, Store};
use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

/// Default well-known bus name for the service.
pub const BUS_NAME: &str = "org.rklipper";

/// Object path the manager is served at.
pub const OBJECT_PATH: &str = "/org/rklipper/Manager";

/// D-Bus interface name (must match the `dbus_interface` attribute below).
pub const INTERFACE: &str = "org.rklipper.Manager";

/// Wire representation of a history entry over D-Bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DbusEntry {
    /// Database row id.
    pub id: i64,
    /// Clipboard text content.
    pub text: String,
    /// MIME type recorded with the text.
    pub mime: String,
    /// Unix timestamp (seconds) of when the entry was recorded.
    pub timestamp: i64,
    /// Whether the entry is pinned.
    pub pinned: bool,
}

impl From<Entry> for DbusEntry {
    fn from(e: Entry) -> Self {
        Self {
            id: e.id,
            text: e.text,
            mime: e.mime,
            timestamp: e.timestamp,
            pinned: e.pinned,
        }
    }
}

impl From<DbusEntry> for Entry {
    fn from(e: DbusEntry) -> Self {
        Self {
            id: e.id,
            text: e.text,
            mime: e.mime,
            timestamp: e.timestamp,
            pinned: e.pinned,
        }
    }
}

/// Last position requested via [`ShowAtCursor`], recorded even in headless
/// mode so tests (and non-GUI consumers) can observe the call.
#[derive(Debug, Default)]
pub struct PopupState {
    /// Requested popup left coordinate.
    pub x: AtomicI32,
    /// Requested popup top coordinate.
    pub y: AtomicI32,
}

impl PopupState {
    /// Read the last requested position.
    pub fn last(&self) -> (i32, i32) {
        (self.x.load(Ordering::SeqCst), self.y.load(Ordering::SeqCst))
    }
}

/// Callback invoked whenever `ShowAtCursor` is received. In GUI mode it
/// forwards the position to the GTK main loop; headless builds record it in
/// a [`PopupState`].
pub type ShowHook = Arc<dyn Fn(i32, i32) + Send + Sync>;

/// Build a [`ShowHook`] that records positions into `state`.
pub fn recording_hook(state: Arc<PopupState>) -> ShowHook {
    Arc::new(move |x: i32, y: i32| {
        state.x.store(x, Ordering::SeqCst);
        state.y.store(y, Ordering::SeqCst);
    })
}

/// The clipboard manager D-Bus interface implementation.
pub struct Manager {
    store: Store,
    actions: Arc<Actions>,
    show_hook: ShowHook,
}

impl Manager {
    /// Create a manager serving `store` with `actions` and routing
    /// `ShowAtCursor` requests to `show_hook`.
    pub fn new(store: Store, actions: Arc<Actions>, show_hook: ShowHook) -> Self {
        Self {
            store,
            actions,
            show_hook,
        }
    }

    /// The action rules in use (shared with the UI).
    pub fn actions(&self) -> &Actions {
        &self.actions
    }
}

#[zbus::dbus_interface(name = "org.rklipper.Manager")]
impl Manager {
    /// Record a clipboard entry. Empty text is silently ignored.
    #[dbus_interface(name = "RecordEntry")]
    fn record_entry(&self, text: String, mime: String) -> zbus::fdo::Result<()> {
        self.store
            .record(&text, &mime)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    /// Ask the popup to show itself anchored near `(x, y)`. The window is
    /// actually positioned by the GNOME Shell extension; this hook only
    /// schedules the show.
    #[dbus_interface(name = "ShowAtCursor")]
    fn show_at_cursor(&self, x: i32, y: i32) -> zbus::fdo::Result<()> {
        eprintln!("rklipper: D-Bus show at ({x}, {y})");
        (self.show_hook)(x, y);
        Ok(())
    }

    /// Return up to `limit` history entries matching `query` (empty query
    /// matches everything), pinned entries first, newest first.
    #[dbus_interface(name = "GetHistory")]
    fn get_history(&self, query: String, limit: u32) -> zbus::fdo::Result<Vec<DbusEntry>> {
        let entries = self
            .store
            .history(&query, limit)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(entries.into_iter().map(Into::into).collect())
    }

    /// Mark an entry as selected and return its text so the caller can copy
    /// it to the clipboard.
    #[dbus_interface(name = "SelectEntry")]
    fn select_entry(&self, id: i64) -> zbus::fdo::Result<String> {
        self.store
            .get(id)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .map(|e| e.text)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("entry {id} not found")))
    }

    /// The compiled action rules matching `text`, as
    /// `(description, command)` pairs with `%s` already substituted.
    #[dbus_interface(name = "GetActions")]
    fn get_actions(&self, text: String) -> Vec<(String, String)> {
        self.actions
            .matches(&text)
            .into_iter()
            .map(|spec| {
                (
                    spec.description,
                    rklipper_core::actions::substitute(&spec.command, &text),
                )
            })
            .collect()
    }
}

/// Serve a [`Manager`] on the session bus under `bus_name`.
pub async fn serve(
    store: Store,
    actions: Arc<Actions>,
    show_hook: ShowHook,
    bus_name: &str,
) -> zbus::Result<zbus::Connection> {
    zbus::ConnectionBuilder::session()?
        .name(bus_name)?
        .serve_at(OBJECT_PATH, Manager::new(store, actions, show_hook))?
        .build()
        .await
}
