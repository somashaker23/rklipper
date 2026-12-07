//! SQLite-backed clipboard history store.
//!
//! The store keeps text entries with their MIME type, timestamp and pinned
//! status. Recording text that is already present deduplicates it: the old
//! row is removed and a fresh row (with the same pinned status) is inserted
//! at the top of the history, exactly like KDE Klipper behaves.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{Error, Result};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    text      TEXT    NOT NULL,
    mime      TEXT    NOT NULL DEFAULT 'text/plain',
    timestamp INTEGER NOT NULL,
    pinned    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_entries_pinned_ts ON entries(pinned DESC, timestamp DESC);
";

/// A single clipboard history entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// Database row id.
    pub id: i64,
    /// Clipboard text content.
    pub text: String,
    /// MIME type recorded with the text.
    pub mime: String,
    /// Unix timestamp (seconds) of when the entry was recorded.
    pub timestamp: i64,
    /// Whether the entry is pinned (never pruned, sorted first).
    pub pinned: bool,
}

/// Clipboard history store backed by SQLite.
///
/// Cheap to clone; every clone shares the same underlying connection.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    max_history: Arc<AtomicUsize>,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Escape user input so it can be used inside a `LIKE ... ESCAPE '\'` clause.
fn escape_like(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for c in query.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn entry_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: row.get(0)?,
        text: row.get(1)?,
        mime: row.get(2)?,
        timestamp: row.get(3)?,
        pinned: row.get::<_, i64>(4)? != 0,
    })
}

impl Store {
    /// Open (creating if necessary) a store backed by the database at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::from_connection(conn)
    }

    /// Open an in-memory store. Mainly useful for tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            max_history: Arc::new(AtomicUsize::new(crate::config::DEFAULT_MAX_HISTORY)),
        })
    }

    /// Set the maximum number of unpinned entries to keep. Older unpinned
    /// entries are pruned automatically after every [`Store::record`].
    pub fn set_max_history(&self, max: usize) {
        self.max_history.store(max, Ordering::Relaxed);
    }

    /// The currently configured history limit.
    pub fn max_history(&self) -> usize {
        self.max_history.load(Ordering::Relaxed)
    }

    /// Record a new clipboard entry, returning the stored row.
    ///
    /// Empty text is ignored and yields `Ok(None)`. If identical text already
    /// exists it is deduplicated: the previous row is removed and a new row
    /// carrying the old pinned status is inserted at the top.
    pub fn record(&self, text: &str, mime: &str) -> Result<Option<Entry>> {
        if text.is_empty() {
            return Ok(None);
        }

        let mut conn = self.conn.lock().expect("store mutex poisoned");
        let tx = conn.transaction()?;

        let existing: Option<i64> = tx
            .query_row(
                "SELECT pinned FROM entries WHERE text = ?1 LIMIT 1",
                params![text],
                |row| row.get(0),
            )
            .optional()?;
        let pinned = existing.unwrap_or(0) != 0;

        tx.execute("DELETE FROM entries WHERE text = ?1", params![text])?;
        tx.execute(
            "INSERT INTO entries (text, mime, timestamp, pinned) VALUES (?1, ?2, ?3, ?4)",
            params![text, mime, unix_now(), pinned as i64],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;

        let entry = entry_by_id(&conn, id)?.expect("row just inserted");
        self.prune_with(&conn)?;
        Ok(Some(entry))
    }

    /// Remove unpinned entries beyond the configured history limit and
    /// return how many rows were removed.
    pub fn prune(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        self.prune_with(&conn)
    }

    fn prune_with(&self, conn: &Connection) -> Result<usize> {
        let limit = self.max_history();
        let removed = conn.execute(
            "DELETE FROM entries
             WHERE pinned = 0
               AND id NOT IN (
                   SELECT id FROM entries WHERE pinned = 0
                   ORDER BY timestamp DESC, id DESC LIMIT ?1
               )",
            params![limit as i64],
        )?;
        Ok(removed)
    }

    /// Return up to `limit` entries, newest first with pinned entries first,
    /// filtered by a substring `query` (empty query matches everything).
    pub fn history(&self, query: &str, limit: u32) -> Result<Vec<Entry>> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, text, mime, timestamp, pinned FROM entries
             WHERE (?1 = '' OR text LIKE '%' || ?1 || '%' ESCAPE '\\')
             ORDER BY pinned DESC, timestamp DESC, id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![escape_like(query), limit], entry_from_row)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Toggle the pinned status of an entry, returning its new state.
    pub fn toggle_pin(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        let changed = conn.execute(
            "UPDATE entries SET pinned = 1 - pinned WHERE id = ?1",
            params![id],
        )?;
        if changed == 0 {
            return Err(Error::NotFound(id));
        }
        let pinned: i64 = conn.query_row(
            "SELECT pinned FROM entries WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        Ok(pinned != 0)
    }

    /// Delete an entry, returning whether a row was removed.
    pub fn delete(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        let changed = conn.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// Fetch a single entry by id.
    pub fn get(&self, id: i64) -> Result<Option<Entry>> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        entry_by_id(&conn, id)
    }

    /// Number of stored entries.
    pub fn len(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))?;
        Ok(count as usize)
    }

    /// Whether the store holds no entries.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

fn entry_by_id(conn: &Connection, id: i64) -> Result<Option<Entry>> {
    let mut stmt =
        conn.prepare("SELECT id, text, mime, timestamp, pinned FROM entries WHERE id = ?1")?;
    let entry = stmt.query_row(params![id], entry_from_row).optional()?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().expect("in-memory store")
    }

    #[test]
    fn record_returns_entry_with_metadata() {
        let s = store();
        let e = s.record("hello", "text/plain").unwrap().unwrap();
        assert_eq!(e.text, "hello");
        assert_eq!(e.mime, "text/plain");
        assert!(!e.pinned);
        assert!(e.timestamp > 0);
        assert_eq!(s.len().unwrap(), 1);
    }

    #[test]
    fn record_ignores_empty_text() {
        let s = store();
        assert!(s.record("", "text/plain").unwrap().is_none());
        assert!(s.is_empty().unwrap());
    }

    #[test]
    fn dedup_moves_existing_entry_to_top() {
        let s = store();
        let first = s.record("one", "text/plain").unwrap().unwrap();
        s.record("two", "text/plain").unwrap().unwrap();

        let again = s.record("one", "text/plain").unwrap().unwrap();
        assert_ne!(again.id, first.id, "dedup re-inserts as a fresh row");
        assert!(again.timestamp >= first.timestamp);

        let history = s.history("", 10).unwrap();
        assert_eq!(history.len(), 2, "no duplicate rows");
        assert_eq!(history[0].text, "one", "re-copied entry moved to top");
        assert_eq!(history[1].text, "two");
    }

    #[test]
    fn dedup_preserves_pinned_status() {
        let s = store();
        let e = s.record("keep", "text/plain").unwrap().unwrap();
        assert!(s.toggle_pin(e.id).unwrap());

        s.record("other", "text/plain").unwrap().unwrap();
        let again = s.record("keep", "text/plain").unwrap().unwrap();
        assert!(again.pinned, "re-copied pinned entry stays pinned");

        let history = s.history("", 10).unwrap();
        assert_eq!(history[0].text, "keep");
        assert!(history[0].pinned);
    }

    #[test]
    fn history_orders_newest_first() {
        let s = store();
        for text in ["a", "b", "c"] {
            s.record(text, "text/plain").unwrap().unwrap();
        }
        let history = s.history("", 10).unwrap();
        let texts: Vec<_> = history.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["c", "b", "a"]);
    }

    #[test]
    fn history_respects_limit() {
        let s = store();
        for text in ["a", "b", "c"] {
            s.record(text, "text/plain").unwrap().unwrap();
        }
        assert_eq!(s.history("", 2).unwrap().len(), 2);
    }

    #[test]
    fn history_filters_by_substring() {
        let s = store();
        s.record("alpha beta", "text/plain").unwrap().unwrap();
        s.record("gamma", "text/plain").unwrap().unwrap();

        let hits = s.history("bet", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "alpha beta");

        assert_eq!(s.history("", 10).unwrap().len(), 2);
    }

    #[test]
    fn history_query_escapes_like_wildcards() {
        let s = store();
        s.record("100% done", "text/plain").unwrap().unwrap();
        s.record("100x done", "text/plain").unwrap().unwrap();
        s.record("100_ done", "text/plain").unwrap().unwrap();

        // '%' in the query is treated as a literal percent sign...
        let hits = s.history("100%", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "100% done");

        // ...and '_' as a literal underscore, not a single-char wildcard.
        let hits = s.history("100_", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "100_ done");

        // A backslash in the query is itself matched literally.
        let hits = s.history("100\\", 10).unwrap();
        assert_eq!(hits.len(), 0);
    }

    #[test]
    fn pinned_entries_sort_first() {
        let s = store();
        let a = s.record("a", "text/plain").unwrap().unwrap();
        s.record("b", "text/plain").unwrap().unwrap();
        s.record("c", "text/plain").unwrap().unwrap();
        s.toggle_pin(a.id).unwrap();

        let history = s.history("", 10).unwrap();
        let texts: Vec<_> = history.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["a", "c", "b"]);
    }

    #[test]
    fn toggle_pin_flips_state() {
        let s = store();
        let e = s.record("x", "text/plain").unwrap().unwrap();
        assert!(s.toggle_pin(e.id).unwrap());
        assert!(!s.toggle_pin(e.id).unwrap());
    }

    #[test]
    fn toggle_pin_missing_entry_errors() {
        let s = store();
        assert!(matches!(s.toggle_pin(999), Err(Error::NotFound(999))));
    }

    #[test]
    fn delete_removes_entry() {
        let s = store();
        let e = s.record("gone", "text/plain").unwrap().unwrap();
        assert!(s.delete(e.id).unwrap());
        assert!(!s.delete(e.id).unwrap());
        assert!(s.is_empty().unwrap());
    }

    #[test]
    fn prune_keeps_recent_unpinned_and_all_pinned() {
        let s = store();
        s.set_max_history(2);

        let pinned = s.record("pinned", "text/plain").unwrap().unwrap();
        s.toggle_pin(pinned.id).unwrap();

        s.record("old1", "text/plain").unwrap().unwrap();
        s.record("old2", "text/plain").unwrap().unwrap();
        s.record("new", "text/plain").unwrap().unwrap();

        let history = s.history("", 10).unwrap();
        let texts: Vec<_> = history.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["pinned", "new", "old2"], "pinned survives pruning");
        assert_eq!(s.len().unwrap(), 3);
    }

    #[test]
    fn prune_is_applied_automatically_on_record() {
        let s = store();
        s.set_max_history(2);
        s.record("1", "text/plain").unwrap().unwrap();
        s.record("2", "text/plain").unwrap().unwrap();
        s.record("3", "text/plain").unwrap().unwrap();
        assert_eq!(s.len().unwrap(), 2);
        let history = s.history("", 10).unwrap();
        let texts: Vec<_> = history.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["3", "2"]);
    }

    #[test]
    fn dedup_does_not_grow_history_beyond_limit() {
        let s = store();
        s.set_max_history(2);
        s.record("1", "text/plain").unwrap().unwrap();
        s.record("2", "text/plain").unwrap().unwrap();
        s.record("1", "text/plain").unwrap().unwrap();
        s.record("3", "text/plain").unwrap().unwrap();
        assert_eq!(s.len().unwrap(), 2);
    }

    #[test]
    fn persistence_across_reopen() {
        let dir = std::env::temp_dir().join(format!("rklipper-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("history.db");

        {
            let s = Store::open(&db).unwrap();
            s.record("persistent", "text/plain").unwrap().unwrap();
        }
        {
            let s = Store::open(&db).unwrap();
            assert_eq!(s.history("", 10).unwrap()[0].text, "persistent");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
