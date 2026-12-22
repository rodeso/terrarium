//! Server-only: the SQLite database where the app keeps data that must
//! survive restarts.
//!
//! The file lives at `data/terrarium.db` (override with TERRARIUM_DB) and is
//! created, with its tables, on first run.
//!
//! Every row belongs to a user. Notes, calendar events, to-dos, chat history
//! and calculations are stored sealed with that user's data key (see
//! `vault.rs`); only what's needed for ordering and date ranges (pin state,
//! whether a to-do is done, times, event dates) stays readable. News feeds and articles are copies of
//! public web pages and are stored as they are.

use crate::calculator::Calculation;
use crate::calendar::{Event, EventInput};
use crate::news::{Article, ArticleSummary, FeedInfo};
use crate::notes::{Note, NoteSummary, snippet};
use crate::radio::Station;
use crate::todos::Todo;
use crate::vault::{Key, VaultError};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_PATH: &str = "data/terrarium.db";

/// Each step upgrades the schema by one version; never edit a step once
/// released, only append new ones.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE notes (
        id         INTEGER PRIMARY KEY,
        title      TEXT    NOT NULL DEFAULT '',
        body       TEXT    NOT NULL DEFAULT '',
        pinned     INTEGER NOT NULL DEFAULT 0,
        created_ms INTEGER NOT NULL,
        updated_ms INTEGER NOT NULL
    );
    CREATE INDEX notes_order ON notes (pinned DESC, updated_ms DESC);",
    "CREATE TABLE feeds (
        id          INTEGER PRIMARY KEY,
        url         TEXT    NOT NULL UNIQUE,
        title       TEXT    NOT NULL DEFAULT '',
        site_url    TEXT,
        added_ms    INTEGER NOT NULL,
        fetched_ms  INTEGER,
        last_error  TEXT
    );
    CREATE TABLE articles (
        id           INTEGER PRIMARY KEY,
        feed_id      INTEGER NOT NULL REFERENCES feeds (id) ON DELETE CASCADE,
        guid         TEXT    NOT NULL,
        url          TEXT,
        title        TEXT    NOT NULL,
        snippet      TEXT    NOT NULL DEFAULT '',
        content_html TEXT    NOT NULL DEFAULT '',
        author       TEXT,
        published_ms INTEGER NOT NULL,
        read         INTEGER NOT NULL DEFAULT 0,
        UNIQUE (feed_id, guid)
    );
    CREATE INDEX articles_by_date ON articles (published_ms DESC);
    CREATE INDEX articles_by_feed ON articles (feed_id, published_ms DESC);",
    // Dates and times are plain local values ("2026-11-14", "15:30"), like a
    // paper diary; a NULL start_time means an all-day event.
    "CREATE TABLE events (
        id          INTEGER PRIMARY KEY,
        title       TEXT    NOT NULL,
        date        TEXT    NOT NULL,
        start_time  TEXT,
        end_time    TEXT,
        location    TEXT    NOT NULL DEFAULT '',
        notes       TEXT    NOT NULL DEFAULT '',
        created_ms  INTEGER NOT NULL,
        updated_ms  INTEGER NOT NULL
    );
    CREATE INDEX events_by_date ON events (date, start_time);",
    // Accounts and encryption. Plain notes and events move to legacy_*
    // tables until the first account claims and encrypts them; feeds get an
    // owner (NULL until claimed). Runs with foreign keys off, so rebuilding
    // `feeds` doesn't cascade to articles.
    "CREATE TABLE users (
        id            INTEGER PRIMARY KEY,
        username      TEXT    NOT NULL UNIQUE COLLATE NOCASE,
        password_file BLOB    NOT NULL,
        dk_password   BLOB    NOT NULL,
        dk_recovery   BLOB    NOT NULL,
        created_ms    INTEGER NOT NULL
    );
    CREATE TABLE devices (
        id           TEXT    PRIMARY KEY,
        user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        wrapped_dk   BLOB    NOT NULL,
        label        TEXT    NOT NULL DEFAULT '',
        created_ms   INTEGER NOT NULL,
        last_used_ms INTEGER NOT NULL,
        expires_ms   INTEGER NOT NULL
    );
    ALTER TABLE notes RENAME TO legacy_notes;
    CREATE TABLE notes (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        pinned     INTEGER NOT NULL DEFAULT 0,
        created_ms INTEGER NOT NULL,
        updated_ms INTEGER NOT NULL,
        sealed     BLOB    NOT NULL
    );
    CREATE INDEX notes_by_user ON notes (user_id, pinned DESC, updated_ms DESC);
    ALTER TABLE events RENAME TO legacy_events;
    CREATE TABLE events (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        date       TEXT    NOT NULL,
        start_time TEXT,
        end_time   TEXT,
        created_ms INTEGER NOT NULL,
        updated_ms INTEGER NOT NULL,
        sealed     BLOB    NOT NULL
    );
    CREATE INDEX events_by_user_date ON events (user_id, date, start_time);
    CREATE TABLE chat_messages (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        created_ms INTEGER NOT NULL,
        sealed     BLOB    NOT NULL
    );
    CREATE INDEX chat_by_user ON chat_messages (user_id, id);
    CREATE TABLE calculations (
        id      INTEGER PRIMARY KEY,
        user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        at_ms   INTEGER NOT NULL,
        sealed  BLOB    NOT NULL
    );
    CREATE INDEX calculations_by_user ON calculations (user_id, id);
    CREATE TABLE feeds_owned (
        id          INTEGER PRIMARY KEY,
        user_id     INTEGER REFERENCES users (id) ON DELETE CASCADE,
        url         TEXT    NOT NULL,
        title       TEXT    NOT NULL DEFAULT '',
        site_url    TEXT,
        added_ms    INTEGER NOT NULL,
        fetched_ms  INTEGER,
        last_error  TEXT,
        UNIQUE (user_id, url)
    );
    INSERT INTO feeds_owned (id, url, title, site_url, added_ms, fetched_ms, last_error)
        SELECT id, url, title, site_url, added_ms, fetched_ms, last_error FROM feeds;
    DROP TABLE feeds;
    ALTER TABLE feeds_owned RENAME TO feeds;",
    // More than one account. The first account becomes the admin, who
    // invites the others; an invite is stored only as a hash of its code.
    "ALTER TABLE users ADD COLUMN admin INTEGER NOT NULL DEFAULT 0;
    UPDATE users SET admin = 1 WHERE id = (SELECT min(id) FROM users);
    CREATE TABLE invites (
        id         INTEGER PRIMARY KEY,
        code_hash  BLOB    NOT NULL UNIQUE,
        created_by INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        created_ms INTEGER NOT NULL,
        expires_ms INTEGER NOT NULL
    );",
    // Each person's choice of model: the server's, or their own cloud API
    // key (sealed with their data key, like their notes).
    "ALTER TABLE users ADD COLUMN model_settings BLOB;",
    // The to-do list on the desktop.
    "CREATE TABLE todos (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        done       INTEGER NOT NULL DEFAULT 0,
        created_ms INTEGER NOT NULL,
        sealed     BLOB    NOT NULL
    );
    CREATE INDEX todos_by_user ON todos (user_id, done, id);",
    // Favorite radio stations.
    "CREATE TABLE stations (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        created_ms INTEGER NOT NULL,
        sealed     BLOB    NOT NULL
    );
    CREATE INDEX stations_by_user ON stations (user_id, id);",
    // Messages (see `relay.rs`). Everything in `wrapped`, `body`, `welcome`
    // and `sealed` was encrypted in a browser; the server has no key to it.
    "CREATE TABLE msg_keys (
        user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
        key_id  TEXT NOT NULL,
        wrapped BLOB NOT NULL
    );
    CREATE TABLE msg_devices (
        id         TEXT    PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        label      TEXT    NOT NULL,
        created_ms INTEGER NOT NULL,
        seen_ms    INTEGER NOT NULL
    );
    CREATE INDEX msg_devices_by_user ON msg_devices (user_id);
    CREATE TABLE msg_packages (
        id          INTEGER PRIMARY KEY,
        device_id   TEXT    NOT NULL REFERENCES msg_devices (id) ON DELETE CASCADE,
        body        BLOB    NOT NULL,
        last_resort INTEGER NOT NULL,
        created_ms  INTEGER NOT NULL
    );
    CREATE INDEX msg_packages_by_device ON msg_packages (device_id, last_resort, id);
    CREATE TABLE msg_chats (
        id         TEXT    PRIMARY KEY,
        kind       TEXT    NOT NULL,
        created_ms INTEGER NOT NULL,
        epoch      INTEGER NOT NULL DEFAULT 0,
        last_seq   INTEGER NOT NULL DEFAULT 0,
        closed     INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE msg_members (
        chat_id    TEXT    NOT NULL REFERENCES msg_chats (id) ON DELETE CASCADE,
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        joined_seq INTEGER NOT NULL,
        read_seq   INTEGER NOT NULL,
        left       INTEGER NOT NULL DEFAULT 0,
        hidden     INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (chat_id, user_id)
    );
    CREATE INDEX msg_members_by_user ON msg_members (user_id);
    CREATE TABLE msg_group (
        chat_id     TEXT    NOT NULL REFERENCES msg_chats (id) ON DELETE CASCADE,
        device_id   TEXT    NOT NULL,
        user_id     INTEGER NOT NULL,
        joined_seq  INTEGER NOT NULL,
        seen_seq    INTEGER NOT NULL,
        welcome     BLOB,
        rejoin      INTEGER NOT NULL DEFAULT 0,
        removed_seq INTEGER,
        PRIMARY KEY (chat_id, device_id)
    );
    CREATE TABLE msg_log (
        chat_id   TEXT    NOT NULL REFERENCES msg_chats (id) ON DELETE CASCADE,
        seq       INTEGER NOT NULL,
        at_ms     INTEGER NOT NULL,
        is_commit INTEGER NOT NULL,
        user_id   INTEGER NOT NULL,
        device_id TEXT    NOT NULL,
        uid       TEXT    NOT NULL,
        epoch     INTEGER NOT NULL,
        body      BLOB    NOT NULL,
        gone      TEXT    NOT NULL DEFAULT '[]',
        PRIMARY KEY (chat_id, seq),
        UNIQUE (chat_id, uid)
    );
    CREATE TABLE msg_history (
        user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        chat_id TEXT    NOT NULL REFERENCES msg_chats (id) ON DELETE CASCADE,
        seq     INTEGER NOT NULL,
        at_ms   INTEGER NOT NULL,
        message INTEGER NOT NULL,
        lost    INTEGER NOT NULL DEFAULT 0,
        sealed  BLOB    NOT NULL,
        PRIMARY KEY (user_id, chat_id, seq)
    );
    CREATE TABLE msg_directory (
        user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
        version INTEGER NOT NULL,
        sealed  BLOB    NOT NULL
    );
    CREATE TABLE msg_blocks (
        user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        blocked_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        PRIMARY KEY (user_id, blocked_id)
    );
    CREATE TABLE msg_reports (
        id          INTEGER PRIMARY KEY,
        at_ms       INTEGER NOT NULL,
        reporter_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        about_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        reason      TEXT    NOT NULL,
        lines       TEXT    NOT NULL
    );",
];

/// Oldest articles beyond this many per feed are dropped after a refresh.
const MAX_ARTICLES_PER_FEED: i64 = 300;
/// Oldest calculations beyond this many per user are dropped.
const MAX_CALCULATIONS: i64 = 1000;

/// Most favorite radio stations per user.
const MAX_STATIONS: usize = 200;

/// Whose data a query touches, and the key to their sealed rows.
#[derive(Clone, Debug)]
pub struct Owner {
    pub id: i64,
    pub key: Key,
}

impl Owner {
    fn context(&self, table: &str) -> String {
        format!("terrarium/{table}/{}", self.id)
    }

    fn seal<T: Serialize>(&self, table: &str, value: &T) -> Vec<u8> {
        self.key.seal_json(&self.context(table), value)
    }

    fn open<T: serde::de::DeserializeOwned>(&self, table: &str, sealed: &[u8]) -> rusqlite::Result<T> {
        self.key.open_json(&self.context(table), sealed).map_err(|VaultError| {
            rusqlite::Error::ToSqlConversionFailure(format!("a row in {table} could not be decrypted").into())
        })
    }
}

/// The sealed part of a note.
#[derive(Serialize, Deserialize, Default)]
struct NoteText {
    title: String,
    body: String,
}

/// The sealed part of an event.
#[derive(Serialize, Deserialize)]
struct EventText {
    title: String,
    location: String,
    notes: String,
}

/// The sealed part of a calculation.
#[derive(Serialize, Deserialize)]
struct CalcText {
    expression: String,
    result: String,
    source: crate::calculator::CalcSource,
    context: Option<String>,
}

/// An account as stored. The blobs are only useful with the user's keys.
pub struct UserRow {
    pub id: i64,
    pub username: String,
    pub password_file: Vec<u8>,
    pub dk_password: Vec<u8>,
    pub dk_recovery: Vec<u8>,
    /// Can invite and remove other accounts.
    pub admin: bool,
}

/// An account as the admin sees it in the list of people.
pub struct MemberRow {
    pub id: i64,
    pub username: String,
    pub admin: bool,
    pub created_ms: i64,
}

/// An invite that hasn't been used yet. The code itself isn't stored.
pub struct InviteRow {
    pub id: i64,
    pub created_ms: i64,
    pub expires_ms: i64,
}

/// What happened to an attempt to join with an invite.
#[derive(Debug, PartialEq, Eq)]
pub enum Joined {
    Created(i64),
    /// Unknown, used, revoked or expired.
    BadInvite,
    NameTaken,
}

pub struct DeviceRow {
    pub id: String,
    pub user_id: i64,
    pub wrapped_dk: Vec<u8>,
    pub label: String,
    pub created_ms: i64,
    pub last_used_ms: i64,
    pub expires_ms: i64,
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
}

impl Db {
    pub fn open_from_env() -> Result<Self, String> {
        let path = std::env::var("TERRARIUM_DB").ok().filter(|p| !p.trim().is_empty()).unwrap_or(DEFAULT_PATH.into());
        if let Some(dir) = Path::new(&path).parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
        }
        let conn = Connection::open(&path).map_err(|e| format!("Can't open database {path}: {e}"))?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(|e| e.to_string())?;
        // Deleted rows are overwritten instead of lingering in free pages.
        conn.pragma_update(None, "secure_delete", "ON").map_err(|e| e.to_string())?;
        // Migrations run before foreign keys are enforced, so a table can be
        // rebuilt without cascading deletes.
        migrate(&conn)?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(|e| e.to_string())?;
        println!("Database: {path}");
        Ok(Self { conn: Arc::new(Mutex::new(conn)), path: PathBuf::from(path) })
    }

    /// A fresh database in memory, for tests.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        Self { conn: Arc::new(Mutex::new(conn)), path: PathBuf::from(":memory:") }
    }

    /// The folder holding the database, where the server key also lives.
    pub fn dir(&self) -> PathBuf {
        self.path.parent().filter(|d| !d.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| ".".into())
    }

    /// Runs `f` with the connection on a blocking-friendly thread.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let inner = self.conn.clone();
        actix_web::web::block(move || {
            let conn = inner.lock().map_err(|_| "The database lock was poisoned".to_string())?;
            f(&conn).map_err(|e| format!("Database error: {e}"))
        })
        .await
        .map_err(|e| format!("Database task failed: {e}"))?
    }
}

// ---------------- Accounts ----------------

impl Db {
    pub async fn user_count(&self) -> Result<i64, String> {
        self.run(|c| c.query_row("SELECT count(*) FROM users", [], |r| r.get(0))).await
    }

    pub async fn user_by_name(&self, username: String) -> Result<Option<UserRow>, String> {
        self.run(move |c| {
            c.query_row(
                "SELECT id, username, password_file, dk_password, dk_recovery, admin FROM users WHERE username = ?1",
                params![username],
                user_from_row,
            )
            .optional()
        })
        .await
    }

    pub async fn user_by_id(&self, id: i64) -> Result<Option<UserRow>, String> {
        self.run(move |c| {
            c.query_row(
                "SELECT id, username, password_file, dk_password, dk_recovery, admin FROM users WHERE id = ?1",
                params![id],
                user_from_row,
            )
            .optional()
        })
        .await
    }

    /// Creates the first account, the admin, only if there is none yet
    /// (None otherwise). `wrap` gets the new id and returns the wrapped data keys
    /// (password, recovery), which are bound to it.
    pub async fn create_first_user(
        &self,
        username: String,
        password_file: Vec<u8>,
        wrap: impl FnOnce(i64) -> (Vec<u8>, Vec<u8>) + Send + 'static,
    ) -> Result<Option<i64>, String> {
        self.run(move |c| {
            let tx = c.unchecked_transaction()?;
            let existing: i64 = tx.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?;
            if existing > 0 {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO users (username, password_file, dk_password, dk_recovery, created_ms, admin) VALUES (?1, ?2, x'', x'', ?3, 1)",
                params![username, password_file, now_ms()],
            )?;
            let id = tx.last_insert_rowid();
            let (dk_password, dk_recovery) = wrap(id);
            tx.execute("UPDATE users SET dk_password = ?2, dk_recovery = ?3 WHERE id = ?1", params![id, dk_password, dk_recovery])?;
            tx.commit()?;
            Ok(Some(id))
        })
        .await
    }

    /// Replaces the login record and the password-wrapped data key, and
    /// forgets every remembered device (they were trusted under the old
    /// password).
    pub async fn set_password(&self, user_id: i64, password_file: Vec<u8>, dk_password: Vec<u8>) -> Result<(), String> {
        self.run(move |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute(
                "UPDATE users SET password_file = ?2, dk_password = ?3 WHERE id = ?1",
                params![user_id, password_file, dk_password],
            )?;
            tx.execute("DELETE FROM devices WHERE user_id = ?1", params![user_id])?;
            tx.commit()
        })
        .await
    }

    pub async fn set_recovery(&self, user_id: i64, dk_recovery: Vec<u8>) -> Result<(), String> {
        self.run(move |c| c.execute("UPDATE users SET dk_recovery = ?2 WHERE id = ?1", params![user_id, dk_recovery]).map(|_| ()))
            .await
    }

    pub async fn add_device(&self, device: DeviceRow) -> Result<(), String> {
        self.run(move |c| {
            c.execute(
                "INSERT INTO devices (id, user_id, wrapped_dk, label, created_ms, last_used_ms, expires_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    device.id,
                    device.user_id,
                    device.wrapped_dk,
                    device.label,
                    device.created_ms,
                    device.last_used_ms,
                    device.expires_ms
                ],
            )
            .map(|_| ())
        })
        .await
    }

    pub async fn device(&self, id: String) -> Result<Option<DeviceRow>, String> {
        self.run(move |c| {
            c.query_row(
                "SELECT id, user_id, wrapped_dk, label, created_ms, last_used_ms, expires_ms FROM devices WHERE id = ?1",
                params![id],
                device_from_row,
            )
            .optional()
        })
        .await
    }

    pub async fn devices(&self, user_id: i64) -> Result<Vec<DeviceRow>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, user_id, wrapped_dk, label, created_ms, last_used_ms, expires_ms FROM devices
                 WHERE user_id = ?1 ORDER BY last_used_ms DESC",
            )?;
            let rows = stmt.query_map(params![user_id], device_from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn touch_device(&self, id: String, expires_ms: i64) -> Result<(), String> {
        self.run(move |c| {
            c.execute("UPDATE devices SET last_used_ms = ?2, expires_ms = ?3 WHERE id = ?1", params![id, now_ms(), expires_ms])
                .map(|_| ())
        })
        .await
    }

    /// Removes one of the user's devices; returns whether it existed.
    pub async fn remove_device(&self, user_id: i64, id: String) -> Result<bool, String> {
        self.run(move |c| c.execute("DELETE FROM devices WHERE id = ?1 AND user_id = ?2", params![id, user_id]).map(|n| n > 0))
            .await
    }

    pub async fn remove_devices_except(&self, user_id: i64, keep: Option<String>) -> Result<(), String> {
        self.run(move |c| {
            c.execute("DELETE FROM devices WHERE user_id = ?1 AND id IS NOT ?2", params![user_id, keep]).map(|_| ())
        })
        .await
    }

    // ---------------- People and invites ----------------

    /// Every account, oldest first.
    pub async fn members(&self) -> Result<Vec<MemberRow>, String> {
        self.run(|c| {
            let mut stmt = c.prepare("SELECT id, username, admin, created_ms FROM users ORDER BY id")?;
            let rows = stmt.query_map([], |r| {
                Ok(MemberRow { id: r.get(0)?, username: r.get(1)?, admin: r.get::<_, i64>(2)? != 0, created_ms: r.get(3)? })
            })?;
            rows.collect()
        })
        .await
    }

    /// Deletes an account that isn't an admin, and with it everything it
    /// owns (notes, events, to-dos, chat, calculations, feeds, devices,
    /// invites).
    /// Returns whether it existed.
    pub async fn remove_member(&self, id: i64) -> Result<bool, String> {
        self.run(move |c| c.execute("DELETE FROM users WHERE id = ?1 AND admin = 0", params![id]).map(|n| n > 0)).await
    }

    pub async fn add_invite(&self, created_by: i64, code_hash: Vec<u8>, expires_ms: i64) -> Result<i64, String> {
        self.run(move |c| {
            c.execute(
                "INSERT INTO invites (code_hash, created_by, created_ms, expires_ms) VALUES (?1, ?2, ?3, ?4)",
                params![code_hash, created_by, now_ms(), expires_ms],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// Invites not yet used, newest first. Expired ones are deleted.
    pub async fn invites(&self) -> Result<Vec<InviteRow>, String> {
        self.run(|c| {
            c.execute("DELETE FROM invites WHERE expires_ms < ?1", params![now_ms()])?;
            let mut stmt = c.prepare("SELECT id, created_ms, expires_ms FROM invites ORDER BY id DESC")?;
            let rows = stmt.query_map([], |r| Ok(InviteRow { id: r.get(0)?, created_ms: r.get(1)?, expires_ms: r.get(2)? }))?;
            rows.collect()
        })
        .await
    }

    pub async fn invite_is_valid(&self, code_hash: Vec<u8>) -> Result<bool, String> {
        self.run(move |c| {
            c.query_row(
                "SELECT count(*) FROM invites WHERE code_hash = ?1 AND expires_ms >= ?2",
                params![code_hash, now_ms()],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
        })
        .await
    }

    pub async fn revoke_invite(&self, id: i64) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM invites WHERE id = ?1", params![id]).map(|_| ())).await
    }

    /// Uses up the invite and creates the account in one step, so an invite
    /// can never make two. `wrap` works as in [`Db::create_first_user`].
    pub async fn create_invited_user(
        &self,
        code_hash: Vec<u8>,
        username: String,
        password_file: Vec<u8>,
        wrap: impl FnOnce(i64) -> (Vec<u8>, Vec<u8>) + Send + 'static,
    ) -> Result<Joined, String> {
        self.run(move |c| {
            let tx = c.unchecked_transaction()?;
            let used = tx.execute("DELETE FROM invites WHERE code_hash = ?1 AND expires_ms >= ?2", params![code_hash, now_ms()])?;
            if used == 0 {
                return Ok(Joined::BadInvite);
            }
            let taken: i64 = tx.query_row("SELECT count(*) FROM users WHERE username = ?1", params![username], |r| r.get(0))?;
            if taken > 0 {
                // Dropping the transaction rolls back, so the invite still works.
                return Ok(Joined::NameTaken);
            }
            tx.execute(
                "INSERT INTO users (username, password_file, dk_password, dk_recovery, created_ms) VALUES (?1, ?2, x'', x'', ?3)",
                params![username, password_file, now_ms()],
            )?;
            let id = tx.last_insert_rowid();
            let (dk_password, dk_recovery) = wrap(id);
            tx.execute("UPDATE users SET dk_password = ?2, dk_recovery = ?3 WHERE id = ?1", params![id, dk_password, dk_recovery])?;
            tx.commit()?;
            Ok(Joined::Created(id))
        })
        .await
    }

    /// Gives the first account everything stored before accounts existed:
    /// notes and events are encrypted into its rows and the plain copies
    /// are deleted, feeds get it as owner. Then the file is compacted so the
    /// plain text doesn't linger in free pages or the write-ahead log.
    pub async fn claim_legacy_data(&self, owner: Owner) -> Result<(usize, usize), String> {
        let counts = self
            .run(move |c| {
                let has = |name: &str| -> rusqlite::Result<bool> {
                    c.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", params![name], |r| {
                        r.get::<_, i64>(0)
                    })
                    .map(|n| n > 0)
                };
                let tx = c.unchecked_transaction()?;
                tx.execute("UPDATE feeds SET user_id = ?1 WHERE user_id IS NULL", params![owner.id])?;
                let mut notes = 0;
                if has("legacy_notes")? {
                    let mut read = tx.prepare("SELECT id, title, body, pinned, created_ms, updated_ms FROM legacy_notes")?;
                    let rows = read.query_map([], |r| {
                        Ok((r.get::<_, i64>(0)?, NoteText { title: r.get(1)?, body: r.get(2)? }, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?))
                    })?;
                    let mut write = tx.prepare(
                        "INSERT INTO notes (id, user_id, pinned, created_ms, updated_ms, sealed) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )?;
                    for row in rows {
                        let (id, text, pinned, created, updated) = row?;
                        write.execute(params![id, owner.id, pinned, created, updated, owner.seal("notes", &text)])?;
                        notes += 1;
                    }
                    drop(write);
                    drop(read);
                    tx.execute_batch("DROP TABLE legacy_notes")?;
                }
                let mut events = 0;
                if has("legacy_events")? {
                    let mut read = tx.prepare(
                        "SELECT id, title, date, start_time, end_time, location, notes, created_ms, updated_ms FROM legacy_events",
                    )?;
                    let rows = read.query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            EventText { title: r.get(1)?, location: r.get(5)?, notes: r.get(6)? },
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, i64>(7)?,
                            r.get::<_, i64>(8)?,
                        ))
                    })?;
                    let mut write = tx.prepare(
                        "INSERT INTO events (id, user_id, date, start_time, end_time, created_ms, updated_ms, sealed)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )?;
                    for row in rows {
                        let (id, text, date, start, end, created, updated) = row?;
                        write.execute(params![id, owner.id, date, start, end, created, updated, owner.seal("events", &text)])?;
                        events += 1;
                    }
                    drop(write);
                    drop(read);
                    tx.execute_batch("DROP TABLE legacy_events")?;
                }
                tx.commit()?;
                Ok((notes, events))
            })
            .await?;
        self.run(|c| c.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")).await?;
        Ok(counts)
    }
}

fn user_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<UserRow> {
    Ok(UserRow {
        id: r.get(0)?,
        username: r.get(1)?,
        password_file: r.get(2)?,
        dk_password: r.get(3)?,
        dk_recovery: r.get(4)?,
        admin: r.get::<_, i64>(5)? != 0,
    })
}

fn device_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DeviceRow> {
    Ok(DeviceRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        wrapped_dk: r.get(2)?,
        label: r.get(3)?,
        created_ms: r.get(4)?,
        last_used_ms: r.get(5)?,
        expires_ms: r.get(6)?,
    })
}

// ---------------- Notes ----------------

impl Db {
    /// Every note of `owner`, decrypted, pinned first, then most recently
    /// edited.
    fn read_notes(c: &Connection, owner: &Owner) -> rusqlite::Result<Vec<Note>> {
        let mut stmt = c.prepare(
            "SELECT id, pinned, created_ms, updated_ms, sealed FROM notes WHERE user_id = ?1
             ORDER BY pinned DESC, updated_ms DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![owner.id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, Vec<u8>>(4)?))
        })?;
        rows.map(|row| {
            let (id, pinned, created_ms, updated_ms, sealed) = row?;
            let text: NoteText = owner.open("notes", &sealed)?;
            Ok(Note { id, title: text.title, body: text.body, pinned, created_ms, updated_ms })
        })
        .collect()
    }

    /// Pinned first, then most recently edited. `query` filters by title or
    /// body, ignoring case. Notes are encrypted, so the filtering happens
    /// here rather than in SQL.
    pub async fn list_notes(&self, owner: Owner, query: String) -> Result<Vec<NoteSummary>, String> {
        self.run(move |c| {
            let needle = query.trim().to_lowercase();
            Ok(Self::read_notes(c, &owner)?
                .into_iter()
                .filter(|n| needle.is_empty() || n.title.to_lowercase().contains(&needle) || n.body.to_lowercase().contains(&needle))
                .map(|n| NoteSummary { id: n.id, snippet: snippet(&n.body), title: n.title, pinned: n.pinned, updated_ms: n.updated_ms })
                .collect())
        })
        .await
    }

    pub async fn get_note(&self, owner: Owner, id: i64) -> Result<Option<Note>, String> {
        self.run(move |c| {
            let row = c
                .query_row(
                    "SELECT pinned, created_ms, updated_ms, sealed FROM notes WHERE id = ?1 AND user_id = ?2",
                    params![id, owner.id],
                    |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Vec<u8>>(3)?)),
                )
                .optional()?;
            row.map(|(pinned, created_ms, updated_ms, sealed)| {
                let text: NoteText = owner.open("notes", &sealed)?;
                Ok(Note { id, title: text.title, body: text.body, pinned, created_ms, updated_ms })
            })
            .transpose()
        })
        .await
    }

    /// Every note in full, most recently edited first (for the model's search).
    pub async fn all_notes(&self, owner: Owner) -> Result<Vec<Note>, String> {
        self.run(move |c| {
            let mut notes = Self::read_notes(c, &owner)?;
            notes.sort_by_key(|n| std::cmp::Reverse(n.updated_ms));
            Ok(notes)
        })
        .await
    }

    pub async fn create_note(&self, owner: Owner) -> Result<Note, String> {
        self.run(move |c| {
            let now = now_ms();
            c.execute(
                "INSERT INTO notes (user_id, created_ms, updated_ms, sealed) VALUES (?1, ?2, ?2, ?3)",
                params![owner.id, now, owner.seal("notes", &NoteText::default())],
            )?;
            Ok(Note { id: c.last_insert_rowid(), title: String::new(), body: String::new(), pinned: false, created_ms: now, updated_ms: now })
        })
        .await
    }

    /// Returns the new `updated_ms`, or None if the note no longer exists.
    pub async fn save_note(&self, owner: Owner, id: i64, title: String, body: String) -> Result<Option<i64>, String> {
        self.run(move |c| {
            let now = now_ms();
            let changed = c.execute(
                "UPDATE notes SET sealed = ?3, updated_ms = ?4 WHERE id = ?1 AND user_id = ?2",
                params![id, owner.id, owner.seal("notes", &NoteText { title, body }), now],
            )?;
            Ok((changed > 0).then_some(now))
        })
        .await
    }

    pub async fn set_pinned(&self, owner: Owner, id: i64, pinned: bool) -> Result<(), String> {
        self.run(move |c| {
            c.execute("UPDATE notes SET pinned = ?3 WHERE id = ?1 AND user_id = ?2", params![id, owner.id, pinned as i64]).map(|_| ())
        })
        .await
    }

    pub async fn delete_note(&self, owner: Owner, id: i64) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM notes WHERE id = ?1 AND user_id = ?2", params![id, owner.id]).map(|_| ())).await
    }
}

// ---------------- Radio ----------------

impl Db {
    /// Favorite radio stations, oldest first, with their row ids. Only the
    /// owner's key can read them, so finding one means opening them all.
    fn open_stations(c: &Connection, owner: &Owner) -> rusqlite::Result<Vec<(i64, Station)>> {
        let mut stmt = c.prepare("SELECT id, sealed FROM stations WHERE user_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map(params![owner.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        rows.map(|row| {
            let (id, sealed) = row?;
            Ok((id, owner.open("stations", &sealed)?))
        })
        .collect()
    }

    pub async fn stations(&self, owner: Owner) -> Result<Vec<Station>, String> {
        self.run(move |c| Ok(Self::open_stations(c, &owner)?.into_iter().map(|(_, s)| s).collect())).await
    }

    /// Adds a favorite; one that's already there stays as it is.
    pub async fn add_station(&self, owner: Owner, station: Station) -> Result<(), String> {
        let added = self
            .run(move |c| {
                let saved = Self::open_stations(c, &owner)?;
                if saved.iter().any(|(_, s)| s.id == station.id) {
                    return Ok(true);
                }
                if saved.len() >= MAX_STATIONS {
                    return Ok(false);
                }
                c.execute(
                    "INSERT INTO stations (user_id, created_ms, sealed) VALUES (?1, ?2, ?3)",
                    params![owner.id, now_ms(), owner.seal("stations", &station)],
                )?;
                Ok(true)
            })
            .await?;
        if added { Ok(()) } else { Err(format!("That's the most favorites you can have ({MAX_STATIONS}). Remove one first.")) }
    }

    pub async fn remove_station(&self, owner: Owner, station_id: String) -> Result<(), String> {
        self.run(move |c| {
            for (id, _) in Self::open_stations(c, &owner)?.into_iter().filter(|(_, s)| s.id == station_id) {
                c.execute("DELETE FROM stations WHERE id = ?1 AND user_id = ?2", params![id, owner.id])?;
            }
            Ok(())
        })
        .await
    }
}

// ---------------- To-dos ----------------

impl Db {
    /// Open to-dos first, then done ones; each in the order they were added.
    pub async fn todos(&self, owner: Owner) -> Result<Vec<Todo>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare("SELECT id, done, sealed FROM todos WHERE user_id = ?1 ORDER BY done, id")?;
            let rows = stmt.query_map(params![owner.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, Vec<u8>>(2)?)))?;
            rows.map(|row| {
                let (id, done, sealed) = row?;
                Ok(Todo { id, text: owner.open("todos", &sealed)?, done })
            })
            .collect()
        })
        .await
    }

    pub async fn add_todo(&self, owner: Owner, text: String) -> Result<Todo, String> {
        self.run(move |c| {
            c.execute(
                "INSERT INTO todos (user_id, created_ms, sealed) VALUES (?1, ?2, ?3)",
                params![owner.id, now_ms(), owner.seal("todos", &text)],
            )?;
            Ok(Todo { id: c.last_insert_rowid(), text, done: false })
        })
        .await
    }

    pub async fn set_todo_done(&self, owner: Owner, id: i64, done: bool) -> Result<(), String> {
        self.run(move |c| {
            c.execute("UPDATE todos SET done = ?3 WHERE id = ?1 AND user_id = ?2", params![id, owner.id, done as i64]).map(|_| ())
        })
        .await
    }

    pub async fn delete_todo(&self, owner: Owner, id: i64) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM todos WHERE id = ?1 AND user_id = ?2", params![id, owner.id]).map(|_| ())).await
    }

    pub async fn clear_done_todos(&self, owner: Owner) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM todos WHERE user_id = ?1 AND done = 1", params![owner.id]).map(|_| ())).await
    }
}

// ---------------- Model settings ----------------

impl Db {
    /// The user's model settings, if they've saved any.
    pub async fn model_settings<T: serde::de::DeserializeOwned + Send + 'static>(&self, owner: Owner) -> Result<Option<T>, String> {
        self.run(move |c| {
            let sealed: Option<Vec<u8>> =
                c.query_row("SELECT model_settings FROM users WHERE id = ?1", params![owner.id], |r| r.get(0))?;
            sealed.map(|s| owner.open("model_settings", &s)).transpose()
        })
        .await
    }

    pub async fn set_model_settings<T: Serialize + Send + 'static>(&self, owner: Owner, settings: T) -> Result<(), String> {
        self.run(move |c| {
            c.execute("UPDATE users SET model_settings = ?2 WHERE id = ?1", params![owner.id, owner.seal("model_settings", &settings)])
                .map(|_| ())
        })
        .await
    }
}

// ---------------- Chat and calculator history ----------------

impl Db {
    /// The user's saved conversation, oldest first.
    pub async fn chat_history<T: serde::de::DeserializeOwned + Send + 'static>(&self, owner: Owner) -> Result<Vec<T>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare("SELECT sealed FROM chat_messages WHERE user_id = ?1 ORDER BY id")?;
            let rows = stmt.query_map(params![owner.id], |r| r.get::<_, Vec<u8>>(0))?;
            rows.map(|sealed| owner.open("chat", &sealed?)).collect()
        })
        .await
    }

    pub async fn append_chat<T: Serialize + Send + 'static>(&self, owner: Owner, entries: Vec<T>) -> Result<(), String> {
        self.run(move |c| {
            let tx = c.unchecked_transaction()?;
            {
                let mut insert = tx.prepare("INSERT INTO chat_messages (user_id, created_ms, sealed) VALUES (?1, ?2, ?3)")?;
                let now = now_ms();
                for entry in &entries {
                    insert.execute(params![owner.id, now, owner.seal("chat", entry)])?;
                }
            }
            tx.commit()
        })
        .await
    }

    pub async fn clear_chat(&self, owner: Owner) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM chat_messages WHERE user_id = ?1", params![owner.id]).map(|_| ())).await
    }

    /// Newest first.
    pub async fn calculations(&self, owner: Owner) -> Result<Vec<Calculation>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare("SELECT id, at_ms, sealed FROM calculations WHERE user_id = ?1 ORDER BY id DESC")?;
            let rows = stmt.query_map(params![owner.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?)))?;
            rows.map(|row| {
                let (id, at_ms, sealed) = row?;
                let text: CalcText = owner.open("calculations", &sealed)?;
                Ok(Calculation {
                    id: id as u64,
                    expression: text.expression,
                    result: text.result,
                    source: text.source,
                    context: text.context,
                    at_ms: at_ms as u64,
                })
            })
            .collect()
        })
        .await
    }

    /// Saves a calculation (its id is assigned here) and drops the oldest
    /// beyond the limit.
    pub async fn add_calculation(&self, owner: Owner, mut calculation: Calculation) -> Result<Calculation, String> {
        self.run(move |c| {
            let text = CalcText {
                expression: calculation.expression.clone(),
                result: calculation.result.clone(),
                source: calculation.source,
                context: calculation.context.clone(),
            };
            c.execute(
                "INSERT INTO calculations (user_id, at_ms, sealed) VALUES (?1, ?2, ?3)",
                params![owner.id, calculation.at_ms as i64, owner.seal("calculations", &text)],
            )?;
            calculation.id = c.last_insert_rowid() as u64;
            c.execute(
                "DELETE FROM calculations WHERE user_id = ?1 AND id NOT IN
                    (SELECT id FROM calculations WHERE user_id = ?1 ORDER BY id DESC LIMIT ?2)",
                params![owner.id, MAX_CALCULATIONS],
            )?;
            Ok(calculation)
        })
        .await
    }

    pub async fn clear_calculations(&self, owner: Owner) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM calculations WHERE user_id = ?1", params![owner.id]).map(|_| ())).await
    }
}

/// An article as parsed from a feed, before it has an id.
pub struct NewArticle {
    pub guid: String,
    pub url: Option<String>,
    pub title: String,
    pub snippet: String,
    pub content_html: String,
    pub author: Option<String>,
    pub published_ms: i64,
}

impl Db {
    // ---------------- News ----------------

    pub async fn feeds(&self, user_id: i64) -> Result<Vec<FeedInfo>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare(
                "SELECT f.id, f.title, f.url, f.site_url, f.last_error, f.fetched_ms,
                        (SELECT count(*) FROM articles a WHERE a.feed_id = f.id AND a.read = 0)
                 FROM feeds f WHERE f.user_id = ?1 ORDER BY lower(f.title), f.id",
            )?;
            let rows = stmt.query_map(params![user_id], |r| {
                Ok(FeedInfo {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    url: r.get(2)?,
                    site_url: r.get(3)?,
                    last_error: r.get(4)?,
                    fetched_ms: r.get(5)?,
                    unread: r.get(6)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    /// Newest first, at most `limit`.
    pub async fn articles(&self, user_id: i64, feed: Option<i64>, unread_only: bool, limit: i64) -> Result<Vec<ArticleSummary>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare(
                "SELECT a.id, a.feed_id, f.title, a.title, a.snippet, a.published_ms, a.read
                 FROM articles a JOIN feeds f ON f.id = a.feed_id
                 WHERE f.user_id = ?4 AND (?1 IS NULL OR a.feed_id = ?1) AND (?2 = 0 OR a.read = 0)
                 ORDER BY a.published_ms DESC, a.id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![feed, unread_only as i64, limit, user_id], |r| {
                Ok(ArticleSummary {
                    id: r.get(0)?,
                    feed_id: r.get(1)?,
                    feed_title: r.get(2)?,
                    title: r.get(3)?,
                    snippet: r.get(4)?,
                    published_ms: r.get(5)?,
                    read: r.get::<_, i64>(6)? != 0,
                })
            })?;
            rows.collect()
        })
        .await
    }

    /// Fetches an article, marking it read if `mark_read` (the reader does;
    /// the model reading it for an answer doesn't).
    pub async fn open_article(&self, user_id: i64, id: i64, mark_read: bool) -> Result<Option<Article>, String> {
        self.run(move |c| {
            if mark_read {
                c.execute(
                    "UPDATE articles SET read = 1 WHERE id = ?1 AND feed_id IN (SELECT id FROM feeds WHERE user_id = ?2)",
                    params![id, user_id],
                )?;
            }
            c.query_row(
                "SELECT a.id, a.feed_id, f.title, a.title, a.url, a.author, a.content_html, a.snippet, a.published_ms, a.read
                 FROM articles a JOIN feeds f ON f.id = a.feed_id WHERE a.id = ?1 AND f.user_id = ?2",
                params![id, user_id],
                |r| {
                    Ok(Article {
                        id: r.get(0)?,
                        feed_id: r.get(1)?,
                        feed_title: r.get(2)?,
                        title: r.get(3)?,
                        url: r.get(4)?,
                        author: r.get(5)?,
                        content_html: r.get(6)?,
                        snippet: r.get(7)?,
                        published_ms: r.get(8)?,
                        read: r.get::<_, i64>(9)? != 0,
                    })
                },
            )
            .optional()
        })
        .await
    }

    pub async fn set_article_read(&self, user_id: i64, id: i64, read: bool) -> Result<(), String> {
        self.run(move |c| {
            c.execute(
                "UPDATE articles SET read = ?2 WHERE id = ?1 AND feed_id IN (SELECT id FROM feeds WHERE user_id = ?3)",
                params![id, read as i64, user_id],
            )
            .map(|_| ())
        })
        .await
    }

    pub async fn mark_all_read(&self, user_id: i64, feed: Option<i64>) -> Result<(), String> {
        self.run(move |c| {
            c.execute(
                "UPDATE articles SET read = 1 WHERE read = 0 AND (?1 IS NULL OR feed_id = ?1)
                    AND feed_id IN (SELECT id FROM feeds WHERE user_id = ?2)",
                params![feed, user_id],
            )
            .map(|_| ())
        })
        .await
    }

    /// Adds a feed, or returns the user's existing one with the same URL.
    pub async fn upsert_feed(&self, user_id: i64, url: String, title: String, site_url: Option<String>) -> Result<i64, String> {
        self.run(move |c| {
            c.execute(
                "INSERT INTO feeds (user_id, url, title, site_url, added_ms) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (user_id, url) DO UPDATE SET title = excluded.title, site_url = excluded.site_url",
                params![user_id, url, title, site_url, now_ms()],
            )?;
            c.query_row("SELECT id FROM feeds WHERE user_id = ?1 AND url = ?2", params![user_id, url], |r| r.get(0))
        })
        .await
    }

    pub async fn remove_feed(&self, user_id: i64, id: i64) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM feeds WHERE id = ?1 AND user_id = ?2", params![id, user_id]).map(|_| ())).await
    }

    /// Stores a fetch result for one of `user_id`'s feeds: new articles are
    /// added (existing ones are left as they are, keeping their read
    /// state), the feed's status is updated, and old articles beyond the
    /// per-feed limit are dropped. Returns how many articles were new.
    pub async fn store_fetch(
        &self,
        user_id: i64,
        feed_id: i64,
        title: Option<String>,
        articles: Vec<NewArticle>,
        error: Option<String>,
    ) -> Result<usize, String> {
        self.run(move |c| {
            let tx = c.unchecked_transaction()?;
            let owned: i64 = tx.query_row("SELECT count(*) FROM feeds WHERE id = ?1 AND user_id = ?2", params![feed_id, user_id], |r| r.get(0))?;
            if owned == 0 {
                return Ok(0);
            }
            let mut added = 0;
            {
                let mut insert = tx.prepare(
                    "INSERT OR IGNORE INTO articles
                        (feed_id, guid, url, title, snippet, content_html, author, published_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )?;
                for a in &articles {
                    added += insert.execute(params![
                        feed_id, a.guid, a.url, a.title, a.snippet, a.content_html, a.author, a.published_ms
                    ])?;
                }
            }
            tx.execute(
                "UPDATE feeds SET fetched_ms = ?2, last_error = ?3, title = coalesce(nullif(?4, ''), title) WHERE id = ?1",
                params![feed_id, now_ms(), error, title],
            )?;
            tx.execute(
                "DELETE FROM articles WHERE feed_id = ?1 AND id NOT IN
                    (SELECT id FROM articles WHERE feed_id = ?1 ORDER BY published_ms DESC LIMIT ?2)",
                params![feed_id, MAX_ARTICLES_PER_FEED],
            )?;
            tx.commit()?;
            Ok(added)
        })
        .await
    }
}

impl Db {
    // ---------------- Calendar ----------------

    /// Events from `from` to `to` inclusive ("YYYY-MM-DD"), by date, all-day
    /// events first, then by start time.
    pub async fn events_between(&self, owner: Owner, from: String, to: String) -> Result<Vec<Event>, String> {
        self.run(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, date, start_time, end_time, sealed FROM events
                 WHERE user_id = ?3 AND date BETWEEN ?1 AND ?2 ORDER BY date, start_time IS NOT NULL, start_time, id",
            )?;
            let rows = stmt.query_map(params![from, to, owner.id], raw_event)?;
            rows.map(|row| open_event(&owner, row?)).collect()
        })
        .await
    }

    /// Inserts (no id) or updates an already validated event. Returns None
    /// if the event to update no longer exists.
    pub async fn save_event(&self, owner: Owner, e: EventInput) -> Result<Option<Event>, String> {
        self.run(move |c| {
            let now = now_ms();
            let sealed = owner.seal("events", &EventText { title: e.title, location: e.location, notes: e.notes });
            let id = match e.id {
                Some(id) => {
                    let changed = c.execute(
                        "UPDATE events SET date = ?3, start_time = ?4, end_time = ?5, sealed = ?6, updated_ms = ?7
                         WHERE id = ?1 AND user_id = ?2",
                        params![id, owner.id, e.date, e.start_time, e.end_time, sealed, now],
                    )?;
                    if changed == 0 {
                        return Ok(None);
                    }
                    id
                }
                None => {
                    c.execute(
                        "INSERT INTO events (user_id, date, start_time, end_time, created_ms, updated_ms, sealed)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                        params![owner.id, e.date, e.start_time, e.end_time, now, sealed],
                    )?;
                    c.last_insert_rowid()
                }
            };
            let row = c
                .query_row(
                    "SELECT id, date, start_time, end_time, sealed FROM events WHERE id = ?1 AND user_id = ?2",
                    params![id, owner.id],
                    raw_event,
                )
                .optional()?;
            row.map(|row| open_event(&owner, row)).transpose()
        })
        .await
    }

    pub async fn delete_event(&self, owner: Owner, id: i64) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM events WHERE id = ?1 AND user_id = ?2", params![id, owner.id]).map(|_| ())).await
    }
}

type RawEvent = (i64, String, Option<String>, Option<String>, Vec<u8>);

fn raw_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEvent> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

fn open_event(owner: &Owner, (id, date, start_time, end_time, sealed): RawEvent) -> rusqlite::Result<Event> {
    let text: EventText = owner.open("events", &sealed)?;
    Ok(Event { id, title: text.title, date, start_time, end_time, location: text.location, notes: text.notes })
}

/// Upgrades the schema. Foreign keys are switched off first (the bundled
/// SQLite enables them by default), so rebuilding a table never cascades
/// into deleting rows that point at it; the caller turns them back on.
fn migrate(conn: &Connection) -> Result<(), String> {
    conn.pragma_update(None, "foreign_keys", "OFF").map_err(|e| e.to_string())?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(|e| e.to_string())?;
    for (i, step) in MIGRATIONS.iter().enumerate().skip(version.max(0) as usize) {
        let next = i as i64 + 1;
        conn.execute_batch(&format!("BEGIN; {step}; PRAGMA user_version = {next}; COMMIT;"))
            .map_err(|e| format!("Database migration {next} failed: {e}"))?;
    }
    Ok(())
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database with the old schema (before accounts) and some data, then
    /// upgraded: notes and events wait in legacy tables, feeds keep their
    /// articles, and claiming encrypts everything for the first user.
    #[test]
    fn upgrade_keeps_old_data_and_claim_encrypts_it() {
        let c = Connection::open_in_memory().unwrap();
        for (i, step) in MIGRATIONS[..3].iter().enumerate() {
            c.execute_batch(&format!("BEGIN; {step}; PRAGMA user_version = {}; COMMIT;", i + 1)).unwrap();
        }
        c.execute_batch(
            "INSERT INTO notes (id, title, body, pinned, created_ms, updated_ms) VALUES (7, 'Groceries', 'milk', 1, 1, 2);
             INSERT INTO events (id, title, date, location, notes, created_ms, updated_ms) VALUES (3, 'Dentist', '2026-12-08', 'Porto', '', 1, 1);
             INSERT INTO feeds (id, url, title, added_ms) VALUES (5, 'https://example.com/feed', 'Example', 1);
             INSERT INTO articles (feed_id, guid, title, published_ms) VALUES (5, 'a', 'Hello', 1);",
        )
        .unwrap();
        migrate(&c).unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        let articles: i64 = c.query_row("SELECT count(*) FROM articles", [], |r| r.get(0)).unwrap();
        assert_eq!(articles, 1, "rebuilding feeds must not delete articles");
        let legacy: String = c.query_row("SELECT title FROM legacy_notes", [], |r| r.get(0)).unwrap();
        assert_eq!(legacy, "Groceries");

        c.execute("INSERT INTO users (id, username, password_file, dk_password, dk_recovery, created_ms) VALUES (1, 'me', x'', x'', x'', 0)", [])
            .unwrap();
        let db = Db { conn: Arc::new(Mutex::new(c)), path: PathBuf::from(":memory:") };
        let owner = Owner { id: 1, key: Key::random() };
        let rt = actix_web::rt::System::new();
        rt.block_on(async {
            assert_eq!(db.claim_legacy_data(owner.clone()).await.unwrap(), (1, 1));
            let notes = db.list_notes(owner.clone(), "GROC".into()).await.unwrap();
            assert_eq!((notes[0].id, notes[0].title.as_str(), notes[0].pinned), (7, "Groceries", true));
            let events = db.events_between(owner.clone(), "2026-12-01".into(), "2026-12-31".into()).await.unwrap();
            assert_eq!((events[0].id, events[0].title.as_str(), events[0].location.as_str()), (3, "Dentist", "Porto"));
            assert_eq!(db.feeds(1).await.unwrap()[0].unread, 1);
            // Another key can't read them, and nothing is stored in plain text.
            let stranger = Owner { id: 1, key: Key::random() };
            assert!(db.list_notes(stranger, String::new()).await.is_err());
            let plain = db
                .run(|c| c.query_row("SELECT count(*) FROM sqlite_master WHERE name LIKE 'legacy_%'", [], |r| r.get::<_, i64>(0)))
                .await
                .unwrap();
            assert_eq!(plain, 0);
        });
    }

    /// An existing install's account becomes the admin when upgrading.
    #[test]
    fn upgrade_makes_the_first_account_admin() {
        let c = Connection::open_in_memory().unwrap();
        for (i, step) in MIGRATIONS[..4].iter().enumerate() {
            c.execute_batch(&format!("BEGIN; {step}; PRAGMA user_version = {}; COMMIT;", i + 1)).unwrap();
        }
        c.execute_batch("INSERT INTO users (id, username, password_file, dk_password, dk_recovery, created_ms) VALUES (4, 'me', x'', x'', x'', 0);")
            .unwrap();
        migrate(&c).unwrap();
        let admin: i64 = c.query_row("SELECT admin FROM users WHERE id = 4", [], |r| r.get(0)).unwrap();
        assert_eq!(admin, 1);
    }

    #[test]
    fn invites_make_one_account_each_and_removal_takes_everything() {
        let db = Db::in_memory();
        let wrap = |_| (vec![1], vec![2]);
        actix_web::rt::System::new().block_on(async {
            let admin = db.create_first_user("Admin".into(), vec![], wrap).await.unwrap().unwrap();
            let far = now_ms() + 60_000;
            db.add_invite(admin, b"code".to_vec(), far).await.unwrap();
            assert!(db.invite_is_valid(b"code".to_vec()).await.unwrap());
            assert!(!db.invite_is_valid(b"other".to_vec()).await.unwrap());

            // A taken name (any case) leaves the invite usable.
            let joined = db.create_invited_user(b"code".to_vec(), "ADMIN".into(), vec![], wrap).await.unwrap();
            assert_eq!(joined, Joined::NameTaken);
            let Joined::Created(bob) = db.create_invited_user(b"code".to_vec(), "Bob".into(), vec![], wrap).await.unwrap() else {
                panic!("the invite should work once")
            };
            let again = db.create_invited_user(b"code".to_vec(), "Eve".into(), vec![], wrap).await.unwrap();
            assert_eq!(again, Joined::BadInvite, "an invite works only once");
            assert!(!db.user_by_id(bob).await.unwrap().unwrap().admin);

            // Expired invites don't work and drop out of the list.
            db.add_invite(admin, b"old".to_vec(), now_ms() - 1).await.unwrap();
            assert_eq!(db.create_invited_user(b"old".to_vec(), "Eve".into(), vec![], wrap).await.unwrap(), Joined::BadInvite);
            assert!(db.invites().await.unwrap().is_empty());

            // Removing Bob takes his data; the admin can't be removed.
            let owner = Owner { id: bob, key: Key::random() };
            db.create_note(owner.clone()).await.unwrap();
            db.add_todo(owner.clone(), "water the fern".into()).await.unwrap();
            db.add_station(owner.clone(), station("a")).await.unwrap();
            db.append_chat(owner.clone(), vec!["hi".to_string()]).await.unwrap();
            db.upsert_feed(bob, "https://example.com/feed".into(), "Example".into(), None).await.unwrap();
            assert!(!db.remove_member(admin).await.unwrap());
            assert!(db.remove_member(bob).await.unwrap());
            let left = db
                .run(move |c| {
                    c.query_row(
                        "SELECT (SELECT count(*) FROM notes) + (SELECT count(*) FROM chat_messages) + (SELECT count(*) FROM feeds)
                            + (SELECT count(*) FROM todos) + (SELECT count(*) FROM stations)",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .await
                .unwrap();
            assert_eq!(left, 0);
            assert_eq!(db.members().await.unwrap().len(), 1);
        });
    }

    #[test]
    fn stations_are_private_and_saved_once() {
        actix_web::rt::System::new().block_on(async {
            let c = Connection::open_in_memory().unwrap();
            migrate(&c).unwrap();
            c.execute_batch(
                "INSERT INTO users (id, username, password_file, dk_password, dk_recovery, created_ms) VALUES (1, 'a', x'', x'', x'', 0), (2, 'b', x'', x'', x'', 0);",
            )
            .unwrap();
            let db = Db { conn: Arc::new(Mutex::new(c)), path: PathBuf::from(":memory:") };
            let (a, b) = (Owner { id: 1, key: Key::random() }, Owner { id: 2, key: Key::random() });
            for id in ["x", "y", "x"] {
                db.add_station(a.clone(), station(id)).await.unwrap();
            }
            assert_eq!(db.stations(a.clone()).await.unwrap(), [station("x"), station("y")]);
            db.remove_station(b.clone(), "x".into()).await.unwrap();
            assert!(db.stations(b).await.unwrap().is_empty());
            db.remove_station(a.clone(), "x".into()).await.unwrap();
            assert_eq!(db.stations(a).await.unwrap(), [station("y")]);
        });
    }

    fn station(id: &str) -> Station {
        Station {
            id: id.into(),
            name: format!("Station {id}"),
            url: "https://radio.example/live".into(),
            homepage: None,
            tags: vec![],
            country: String::new(),
            codec: "MP3".into(),
            bitrate: 128,
        }
    }

    #[test]
    fn rows_are_scoped_to_their_owner() {
        let c = Connection::open_in_memory().unwrap();
        migrate(&c).unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        c.execute_batch(
            "INSERT INTO users (id, username, password_file, dk_password, dk_recovery, created_ms) VALUES (1, 'a', x'', x'', x'', 0), (2, 'b', x'', x'', x'', 0);",
        )
        .unwrap();
        let db = Db { conn: Arc::new(Mutex::new(c)), path: PathBuf::from(":memory:") };
        let (a, b) = (Owner { id: 1, key: Key::random() }, Owner { id: 2, key: Key::random() });
        actix_web::rt::System::new().block_on(async {
            let note = db.create_note(a.clone()).await.unwrap();
            db.save_note(a.clone(), note.id, "Mine".into(), "secret".into()).await.unwrap();
            assert!(db.get_note(b.clone(), note.id).await.unwrap().is_none());
            assert!(db.save_note(b.clone(), note.id, "x".into(), "y".into()).await.unwrap().is_none());
            db.delete_note(b.clone(), note.id).await.unwrap();
            assert_eq!(db.get_note(a.clone(), note.id).await.unwrap().unwrap().body, "secret");
            db.append_chat(a.clone(), vec!["hi".to_string()]).await.unwrap();
            assert!(db.chat_history::<String>(b.clone()).await.unwrap().is_empty());
            assert_eq!(db.chat_history::<String>(a.clone()).await.unwrap(), ["hi"]);

            // To-dos: b can't see, tick or delete a's; done ones sort last.
            let first = db.add_todo(a.clone(), "water the fern".into()).await.unwrap();
            let second = db.add_todo(a.clone(), "buy soil".into()).await.unwrap();
            db.set_todo_done(b.clone(), first.id, true).await.unwrap();
            db.delete_todo(b.clone(), second.id).await.unwrap();
            assert!(db.todos(b.clone()).await.unwrap().is_empty());
            assert_eq!(db.todos(a.clone()).await.unwrap(), [first.clone(), second.clone()]);
            db.set_todo_done(a.clone(), first.id, true).await.unwrap();
            assert_eq!(db.todos(a.clone()).await.unwrap(), [second.clone(), Todo { done: true, ..first }]);
            db.clear_done_todos(b.clone()).await.unwrap();
            assert_eq!(db.todos(a.clone()).await.unwrap().len(), 2);
            db.clear_done_todos(a.clone()).await.unwrap();
            assert_eq!(db.todos(a.clone()).await.unwrap(), [second]);
        });
    }
}
