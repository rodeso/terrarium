//! Server-only: the relay behind Messages. It passes sealed messages
//! between browsers, keeps them until every browser in the chat has them,
//! and keeps each person's own sealed history. It can't read any of it
//! (see `e2ee.rs`); what it does see is who is in which chat, and when and
//! how much they write.
//!
//! Each chat has a numbered log. A change to the encrypted group (a
//! *commit*) is accepted only if it was made on top of the latest one, and a
//! message only if it was sealed for the latest one, so every browser goes
//! through the same log in the same order.

use crate::db::{Db, now_ms};
use crate::e2ee::ChatKind;
use crate::messaging::*;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Browsers not seen for this long are dropped from their chats.
const DEVICE_LIFETIME_MS: i64 = 90 * DAY_MS;
/// Key packages expire in the browser after about 84 days; drop them sooner.
const PACKAGE_LIFETIME_MS: i64 = 60 * DAY_MS;
const RENEW_MS: i64 = 30 * DAY_MS;
const MAX_DEVICES: i64 = 20;
const MAX_PACKAGES: usize = 100;
const MAX_CHATS: i64 = 500;
const HISTORY_PAGE: i64 = 60;

const MAX_PACKAGE_BYTES: usize = 8 * 1024;
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
const MAX_COMMIT_BYTES: usize = 1024 * 1024;
const MAX_DIRECTORY_BYTES: usize = 1024 * 1024;

const NOT_HERE: &str = "You're not in that chat any more.";
const ODD: &str = "That request isn't valid. Reload the page and try again.";

/// An answer for the person asking, and who else should look for news.
type Told<T> = Result<(T, Vec<i64>), String>;

// ======================================================================
// Live updates and rate limits
// ======================================================================

/// Open browsers, and how often each person has done things lately.
#[derive(Default)]
pub struct Relay {
    listeners: Mutex<HashMap<i64, Vec<UnboundedSender<()>>>>,
    recent: Mutex<HashMap<(i64, &'static str), VecDeque<Instant>>>,
}

impl Relay {
    pub fn listen(&self, user_id: i64) -> UnboundedReceiver<()> {
        let (tx, rx) = unbounded_channel();
        let mut all = self.listeners.lock().unwrap();
        all.retain(|_, list| {
            list.retain(|l| !l.is_closed());
            !list.is_empty()
        });
        all.entry(user_id).or_default().push(tx);
        rx
    }

    /// Tells these people's open browsers to look for news. What changed
    /// isn't said, only that something did.
    pub fn poke(&self, users: &[i64]) {
        let all = self.listeners.lock().unwrap();
        for user in users.iter().collect::<BTreeSet<_>>() {
            for listener in all.get(user).into_iter().flatten() {
                let _ = listener.send(());
            }
        }
    }

    /// Refuses the `most + 1`th time within `seconds`.
    pub fn limit(&self, user_id: i64, what: &'static str, most: usize, seconds: u64) -> Result<(), String> {
        let window = Duration::from_secs(seconds);
        let mut recent = self.recent.lock().unwrap();
        let times = recent.entry((user_id, what)).or_default();
        while times.front().is_some_and(|t| t.elapsed() > window) {
            times.pop_front();
        }
        if times.len() >= most {
            return Err("That's a lot in a short time. Wait a little and try again.".into());
        }
        times.push_back(Instant::now());
        Ok(())
    }
}

/// The live connection: sends a short text whenever there may be news. It
/// ends with the session.
pub async fn live(
    req: actix_web::HttpRequest,
    body: actix_web::web::Payload,
    state: actix_web::web::Data<crate::server::AppState>,
) -> Result<actix_web::HttpResponse, actix_web::Error> {
    use actix_web::{HttpMessage, HttpResponse};
    let Some(user) = req.extensions().get::<crate::accounts::User>().cloned() else {
        return Ok(HttpResponse::Unauthorized().finish());
    };
    // Browsers let any site open a WebSocket here, cookies included.
    if !crate::accounts::same_origin(&req, true) {
        return Ok(HttpResponse::Forbidden().finish());
    }
    let (response, mut session, mut incoming) = actix_ws::handle(&req, body)?;
    let mut news = state.relay.listen(user.id);
    actix_web::rt::spawn(async move {
        let mut beat = tokio::time::interval(Duration::from_secs(25));
        let mut answered = Instant::now();
        loop {
            tokio::select! {
                got = news.recv() => {
                    // Several at once need only one look.
                    while news.try_recv().is_ok() {}
                    if got.is_none() || !state.accounts.is_session(&user) || session.text("news").await.is_err() {
                        break;
                    }
                }
                _ = beat.tick() => {
                    if !state.accounts.is_session(&user) || answered.elapsed() > Duration::from_secs(80) || session.ping(b"").await.is_err() {
                        break;
                    }
                }
                message = incoming.recv() => match message {
                    Some(Ok(actix_ws::Message::Ping(bytes))) => {
                        answered = Instant::now();
                        if session.pong(&bytes).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(actix_ws::Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => answered = Instant::now(),
                },
            }
        }
        let _ = session.close(None).await;
    });
    Ok(response)
}

// ======================================================================
// Storage
// ======================================================================

fn kind_text(kind: ChatKind) -> &'static str {
    match kind {
        ChatKind::Direct => "direct",
        ChatKind::Group => "group",
    }
}

fn is_id(text: &str) -> bool {
    (8..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn ids(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<i64>> {
    c.prepare_cached(sql)?.query_map(p, |r| r.get(0))?.collect()
}
fn names(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<String>> {
    c.prepare_cached(sql)?.query_map(p, |r| r.get(0))?.collect()
}
fn exists(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<bool> {
    c.prepare_cached(sql)?.exists(p)
}

fn members(c: &Connection, chat: &str) -> rusqlite::Result<Vec<i64>> {
    ids(c, "SELECT user_id FROM msg_members WHERE chat_id = ? AND left = 0", [chat])
}
fn is_member(c: &Connection, chat: &str, user: i64) -> rusqlite::Result<bool> {
    exists(c, "SELECT 1 FROM msg_members WHERE chat_id = ? AND user_id = ? AND left = 0", params![chat, user])
}
/// Everyone who shares a chat with `user`, and the user.
fn chat_mates(c: &Connection, user: i64) -> rusqlite::Result<Vec<i64>> {
    ids(
        c,
        "SELECT ?1 UNION SELECT b.user_id FROM msg_members a JOIN msg_members b USING (chat_id)
         WHERE a.user_id = ?1 AND a.left = 0 AND b.left = 0",
        [user],
    )
}
fn blocked_between(c: &Connection, a: i64, b: i64) -> rusqlite::Result<bool> {
    exists(c, "SELECT 1 FROM msg_blocks WHERE user_id = ?1 AND blocked_id = ?2 OR user_id = ?2 AND blocked_id = ?1", [a, b])
}

/// Browsers in the encrypted group that shouldn't be: their person left,
/// they were removed, or they asked to be let in again.
fn gone(c: &Connection, chat: &str) -> rusqlite::Result<Vec<String>> {
    names(
        c,
        "SELECT g.device_id FROM msg_group g
         LEFT JOIN msg_devices d ON d.id = g.device_id
         LEFT JOIN msg_members m ON m.chat_id = g.chat_id AND m.user_id = g.user_id AND m.left = 0
         WHERE g.chat_id = ? AND g.removed_seq IS NULL AND (g.rejoin = 1 OR d.id IS NULL OR m.user_id IS NULL)",
        [chat],
    )
}

/// Drops log entries that every browser still in need of them has.
fn prune(c: &Connection, chat: &str) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM msg_group WHERE chat_id = ?1 AND (removed_seq <= seen_seq
           OR removed_seq IS NOT NULL AND (rejoin = 1 OR device_id NOT IN (SELECT id FROM msg_devices)))",
        [chat],
    )?;
    c.execute(
        "DELETE FROM msg_log WHERE chat_id = ?1 AND seq <= coalesce(
           (SELECT min(g.seen_seq) FROM msg_group g JOIN msg_devices d ON d.id = g.device_id
            WHERE g.chat_id = ?1 AND g.rejoin = 0),
           (SELECT last_seq FROM msg_chats WHERE id = ?1))",
        [chat],
    )?;
    Ok(())
}

/// The next place in a chat's log.
fn next_seq(c: &Connection, chat: &str) -> rusqlite::Result<i64> {
    c.query_row("UPDATE msg_chats SET last_seq = last_seq + 1 WHERE id = ? RETURNING last_seq", [chat], |r| r.get(0))
}

struct ChatRow {
    epoch: u64,
    kind: String,
    closed: bool,
}
fn chat_row(c: &Connection, chat: &str) -> rusqlite::Result<Option<ChatRow>> {
    c.query_row("SELECT epoch, kind, closed FROM msg_chats WHERE id = ?", [chat], |r| {
        Ok(ChatRow { epoch: r.get::<_, i64>(0)? as u64, kind: r.get(1)?, closed: r.get(2)? })
    })
    .optional()
}

fn owns_device(c: &Connection, user: i64, device: &str) -> rusqlite::Result<bool> {
    exists(c, "SELECT 1 FROM msg_devices WHERE id = ? AND user_id = ?", params![device, user])
}
fn in_group(c: &Connection, chat: &str, device: &str) -> rusqlite::Result<bool> {
    exists(c, "SELECT 1 FROM msg_group WHERE chat_id = ? AND device_id = ? AND removed_seq IS NULL", [chat, device])
}

/// Applies a commit to the tables, inside a transaction.
fn apply_commit(t: &Transaction, user: i64, chat: &str, device: &str, commit: CommitIn) -> rusqlite::Result<Told<Posted>> {
    let refuse = |why: &str| Ok(Err(why.to_string()));
    let Some(row) = chat_row(t, chat)? else { return refuse(NOT_HERE) };
    if !is_member(t, chat, user)? || row.closed || !owns_device(t, user, device)? || !in_group(t, chat, device)? {
        return refuse(NOT_HERE);
    }
    if exists(t, "SELECT 1 FROM msg_log WHERE chat_id = ? AND uid = ?", [chat, &commit.uid])? {
        return Ok(Ok((Posted::Done, Vec::new())));
    }
    if commit.epoch != row.epoch {
        return Ok(Ok((Posted::Stale, Vec::new())));
    }
    if commit.commit.0.len() > MAX_COMMIT_BYTES || commit.welcome.as_ref().is_some_and(|w| w.0.len() > MAX_COMMIT_BYTES) || !is_id(&commit.uid) {
        return refuse(ODD);
    }
    if commit.added.is_empty() != commit.welcome.is_none() || commit.removed.iter().any(|d| d == device) {
        return refuse(ODD);
    }

    let now = now_ms();
    let was_gone: Vec<String> = gone(t, chat)?.into_iter().filter(|d| commit.removed.contains(d)).collect();
    let mut told = members(t, chat)?;
    let seq = next_seq(t, chat)?;

    for id in &commit.people_removed {
        if *id != user {
            t.execute("UPDATE msg_members SET left = 1 WHERE chat_id = ? AND user_id = ?", params![chat, id])?;
        }
    }
    for device in &commit.removed {
        // Kept until that browser has read what came before.
        t.execute(
            "UPDATE msg_group SET removed_seq = ? WHERE chat_id = ? AND device_id = ? AND removed_seq IS NULL",
            params![seq, chat, device],
        )?;
    }
    for id in &commit.people_added {
        if !exists(t, "SELECT 1 FROM users WHERE id = ?", [id])? {
            return refuse("That person no longer has an account here.");
        }
        if blocked_between(t, user, *id)? {
            return refuse("You can't add someone you've blocked, or who has blocked you.");
        }
        t.execute(
            "INSERT INTO msg_members (chat_id, user_id, joined_seq, read_seq) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT DO UPDATE SET left = 0, hidden = 0, joined_seq = ?3",
            params![chat, id, seq],
        )?;
    }
    let people = members(t, chat)?;
    if people.len() > if row.kind == "direct" { 2 } else { MAX_PEOPLE } {
        return refuse("There are too many people in this chat.");
    }
    for added in &commit.added {
        let owner: Option<i64> = t.query_row("SELECT user_id FROM msg_devices WHERE id = ?", [added], |r| r.get(0)).optional()?;
        if !owner.is_some_and(|o| people.contains(&o)) || in_group(t, chat, added)? {
            // It changed while the commit was being made.
            return Ok(Ok((Posted::Stale, Vec::new())));
        }
        t.execute(
            "INSERT OR REPLACE INTO msg_group (chat_id, device_id, user_id, joined_seq, seen_seq, welcome) VALUES (?1, ?2, ?3, ?4, ?4 - 1, ?5)",
            params![chat, added, owner, seq, commit.welcome.as_ref().map(|w| &w.0)],
        )?;
    }
    t.execute(
        "INSERT INTO msg_log (chat_id, seq, at_ms, is_commit, user_id, device_id, uid, epoch, body, gone) VALUES (?, ?, ?, 1, ?, ?, ?, ?, ?, ?)",
        params![chat, seq, now, user, device, commit.uid, commit.epoch as i64, commit.commit.0, serde_json::to_string(&was_gone).unwrap()],
    )?;
    t.execute("UPDATE msg_chats SET epoch = epoch + 1 WHERE id = ?", [chat])?;
    told.extend(people);
    Ok(Ok((Posted::Done, told)))
}

impl Db {
    /// Runs `f` in a transaction that is undone unless it succeeds.
    async fn change<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> rusqlite::Result<Result<T, String>> + Send + 'static,
    ) -> Result<Result<T, String>, String> {
        self.run(move |c| {
            let t = c.unchecked_transaction()?;
            let result = f(&t)?;
            if result.is_ok() {
                t.commit()?;
            }
            Ok(result)
        })
        .await
    }

    // ---------------- Keys and browsers ----------------

    pub async fn message_key(&self, user: i64) -> Result<Option<WrappedKey>, String> {
        self.run(move |c| {
            c.query_row("SELECT key_id, wrapped FROM msg_keys WHERE user_id = ?", [user], |r| {
                Ok(WrappedKey { id: r.get(0)?, wrapped: Blob(r.get(1)?) })
            })
            .optional()
        })
        .await
    }

    pub async fn set_message_key(&self, user: i64, key: WrappedKey, replaces: Option<String>) -> Result<Vec<i64>, String> {
        if key.wrapped.0.len() > 1024 || !is_id(&key.id) {
            return Err(ODD.into());
        }
        self.change(move |t| {
            let current: Option<String> = t.query_row("SELECT key_id FROM msg_keys WHERE user_id = ?", [user], |r| r.get(0)).optional()?;
            if current != replaces {
                return Ok(Err("Messages was set up in another browser just now. Reload the page.".into()));
            }
            t.execute(
                "INSERT INTO msg_keys (user_id, key_id, wrapped) VALUES (?1, ?2, ?3) ON CONFLICT DO UPDATE SET key_id = ?2, wrapped = ?3",
                params![user, key.id, key.wrapped.0],
            )?;
            if current.is_none_or(|c| c == key.id) {
                return Ok(Ok(Vec::new()));
            }
            // Nobody can open what the old key sealed any more.
            for table in ["msg_devices", "msg_history", "msg_directory"] {
                t.execute(&format!("DELETE FROM {table} WHERE user_id = ?"), [user])?;
            }
            // Chats this person had left would only be empty entries now.
            t.execute("UPDATE msg_members SET hidden = 1 WHERE user_id = ? AND left = 1", [user])?;
            t.execute("DELETE FROM msg_chats WHERE NOT EXISTS (SELECT 1 FROM msg_members WHERE chat_id = msg_chats.id AND (left = 0 OR hidden = 0))", [])?;
            Ok(Ok(chat_mates(t, user)?))
        })
        .await?
    }

    pub async fn add_message_device(&self, user: i64, device: NewDevice, label: String) -> Result<Vec<i64>, String> {
        let sizes = device.packages.iter().chain([&device.last_resort]).all(|p| p.0.len() <= MAX_PACKAGE_BYTES);
        if !is_id(&device.id) || !sizes || device.packages.len() > MAX_PACKAGES {
            return Err(ODD.into());
        }
        self.change(move |t| {
            if !exists(t, "SELECT 1 FROM msg_keys WHERE user_id = ? AND key_id = ?", params![user, device.key_id])? {
                return Ok(Err(KEY_REPLACED.into()));
            }
            if exists(t, "SELECT 1 FROM msg_devices WHERE id = ?", [&device.id])? {
                return Ok(if owns_device(t, user, &device.id)? { Ok(Vec::new()) } else { Err(ODD.into()) });
            }
            // Make room by dropping the ones unused the longest.
            t.execute(
                "DELETE FROM msg_devices WHERE id IN (SELECT id FROM msg_devices WHERE user_id = ? ORDER BY seen_ms DESC LIMIT -1 OFFSET ?)",
                params![user, MAX_DEVICES - 1],
            )?;
            t.execute(
                "INSERT INTO msg_devices (id, user_id, label, created_ms, seen_ms) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![device.id, user, label, now_ms()],
            )?;
            insert_packages(t, &device.id, &device.packages, Some(&device.last_resort))?;
            Ok(Ok(chat_mates(t, user)?))
        })
        .await?
    }

    pub async fn add_key_packages(&self, user: i64, device: String, packages: Vec<Blob>, last_resort: Option<Blob>) -> Result<(), String> {
        if packages.len() > MAX_PACKAGES || packages.iter().chain(&last_resort).any(|p| p.0.len() > MAX_PACKAGE_BYTES) {
            return Err(ODD.into());
        }
        self.change(move |t| {
            if !owns_device(t, user, &device)? {
                return Ok(Err(ODD.into()));
            }
            insert_packages(t, &device, &packages, last_resort.as_ref())?;
            let have: i64 = t.query_row("SELECT count(*) FROM msg_packages WHERE device_id = ?", [&device], |r| r.get(0))?;
            Ok(if have > 2 * MAX_PACKAGES as i64 { Err(ODD.into()) } else { Ok(()) })
        })
        .await?
    }

    pub async fn message_devices(&self, user: i64) -> Result<Vec<MessageDevice>, String> {
        self.run(move |c| {
            c.prepare("SELECT id, label, created_ms, seen_ms FROM msg_devices WHERE user_id = ? ORDER BY seen_ms DESC")?
                .query_map([user], |r| Ok(MessageDevice { id: r.get(0)?, label: r.get(1)?, created_ms: r.get(2)?, seen_ms: r.get(3)? }))?
                .collect()
        })
        .await
    }

    pub async fn remove_message_device(&self, user: i64, id: String) -> Result<Vec<i64>, String> {
        self.run(move |c| {
            c.execute("DELETE FROM msg_devices WHERE id = ? AND user_id = ?", params![id, user])?;
            chat_mates(c, user)
        })
        .await
    }

    pub async fn claim_packages(&self, user: i64, people: Vec<i64>, devices: Vec<String>) -> Result<Vec<Claimed>, String> {
        if people.len() > MAX_PEOPLE || devices.len() > 20 * MAX_PEOPLE {
            return Err(ODD.into());
        }
        self.change(move |t| {
            let mut wanted = Vec::new();
            for person in people {
                if person != user && blocked_between(t, user, person)? {
                    return Ok(Err("You can't message someone you've blocked, or who has blocked you.".into()));
                }
                wanted.extend(names(t, "SELECT id FROM msg_devices WHERE user_id = ?", [person])?);
            }
            let mates = chat_mates(t, user)?;
            for device in devices {
                let owner: Option<i64> = t.query_row("SELECT user_id FROM msg_devices WHERE id = ?", [&device], |r| r.get(0)).optional()?;
                if owner.is_some_and(|o| mates.contains(&o)) {
                    wanted.push(device);
                }
            }
            let mut claimed = Vec::new();
            for id in wanted.into_iter().collect::<BTreeSet<_>>() {
                let found = t
                    .query_row(
                        "SELECT p.id, p.body, p.last_resort, d.user_id FROM msg_packages p JOIN msg_devices d ON d.id = p.device_id
                         WHERE d.id = ? AND p.created_ms > ? ORDER BY p.last_resort, p.id LIMIT 1",
                        params![id, now_ms() - PACKAGE_LIFETIME_MS],
                        |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, bool>(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let Some((row, body, last_resort, user_id)) = found else { continue };
                if !last_resort {
                    t.execute("DELETE FROM msg_packages WHERE id = ?", [row])?;
                }
                claimed.push(Claimed { device: DeviceRef { id, user_id }, package: Blob(body) });
            }
            Ok(Ok(claimed))
        })
        .await?
    }

    pub async fn find_person(&self, user: i64, username: String) -> Result<Result<Someone, String>, String> {
        self.run(move |c| {
            let name = username.trim().trim_start_matches('@').to_string();
            let found = c
                .query_row("SELECT id, username FROM users WHERE username = ?", [&name], |r| Ok(Someone { user_id: r.get(0)?, username: r.get(1)? }))
                .optional()?;
            let Some(found) = found else {
                return Ok(Err(format!("Nobody here is called “{name}”. Check the spelling: it has to match exactly.")));
            };
            if found.user_id == user {
                return Ok(Err("That's you.".into()));
            }
            if !exists(c, "SELECT 1 FROM msg_devices WHERE user_id = ?", [found.user_id])? {
                return Ok(Err(format!("{} hasn't used Messages yet. They need to sign in to Terrarium once first.", found.username)));
            }
            Ok(Ok(found))
        })
        .await
    }

    // ---------------- Chats ----------------

    #[allow(clippy::too_many_arguments)]
    pub async fn create_chat(&self, user: i64, chat: String, kind: ChatKind, device: String, commit: CommitIn, fresh: bool) -> Result<Told<Created>, String> {
        if !is_id(&chat) || commit.epoch != 0 {
            return Ok(Err(ODD.into()));
        }
        self.change(move |t| {
            if !owns_device(t, user, &device)? {
                return Ok(Err("This browser isn't set up for Messages. Reload the page.".into()));
            }
            // Asked twice, after a lost answer.
            if exists(t, "SELECT 1 FROM msg_log WHERE chat_id = ? AND uid = ? AND user_id = ?", params![chat, commit.uid, user])? {
                return Ok(Ok((Created::Done, Vec::new())));
            }
            if exists(t, "SELECT 1 FROM msg_chats WHERE id = ?", [&chat])? {
                return Ok(Err(ODD.into()));
            }
            let count: i64 = t.query_row("SELECT count(*) FROM msg_members WHERE user_id = ? AND left = 0", [user], |r| r.get(0))?;
            if count >= MAX_CHATS {
                return Ok(Err(format!("You can be in up to {MAX_CHATS} chats. Leave one first.")));
            }
            let mut told = Vec::new();
            if kind == ChatKind::Direct {
                let [other] = commit.people_added[..] else { return Ok(Err(ODD.into())) };
                let have = names(
                    t,
                    "SELECT c.id FROM msg_chats c JOIN msg_members a ON a.chat_id = c.id JOIN msg_members b ON b.chat_id = c.id
                     WHERE c.kind = 'direct' AND c.closed = 0 AND a.user_id = ? AND a.left = 0 AND b.user_id = ? AND b.left = 0",
                    [user, other],
                )?;
                if !fresh && let Some(have) = have.first() {
                    return Ok(Ok((Created::Exists(have.clone()), Vec::new())));
                }
                for old in have {
                    t.execute("UPDATE msg_chats SET closed = 1 WHERE id = ?", [old])?;
                    told = vec![user, other];
                }
            }
            let now = now_ms();
            t.execute("INSERT INTO msg_chats (id, kind, created_ms) VALUES (?, ?, ?)", params![chat, kind_text(kind), now])?;
            t.execute("INSERT INTO msg_members (chat_id, user_id, joined_seq, read_seq) VALUES (?, ?, 0, 0)", params![chat, user])?;
            t.execute("INSERT INTO msg_group (chat_id, device_id, user_id, joined_seq, seen_seq) VALUES (?, ?, ?, 0, 0)", params![chat, device, user])?;
            Ok(match apply_commit(t, user, &chat, &device, commit)? {
                Err(e) => Err(e),
                Ok((Posted::Stale, _)) => Err("Someone's browsers changed just now. Try again.".into()),
                Ok((Posted::Done, more)) => {
                    told.extend(more);
                    Ok((Created::Done, told))
                }
            })
        })
        .await
    }

    pub async fn commit_change(&self, user: i64, chat: String, device: String, commit: CommitIn) -> Result<Told<Posted>, String> {
        // A stale answer must undo what was done before finding out.
        let stale = "\0stale";
        let result = self
            .change(move |t| {
                Ok(match apply_commit(t, user, &chat, &device, commit)? {
                    Ok((Posted::Stale, _)) => Err(stale.into()),
                    other => other,
                })
            })
            .await?;
        Ok(if result.as_ref().is_err_and(|e| e == stale) { Ok((Posted::Stale, Vec::new())) } else { result })
    }

    pub async fn post_message(&self, user: i64, chat: String, device: String, message: MessageIn) -> Result<Told<Posted>, String> {
        if message.body.0.len() > MAX_MESSAGE_BYTES || message.copy.0.len() > MAX_MESSAGE_BYTES || !is_id(&message.uid) {
            return Ok(Err("That message is too long.".into()));
        }
        self.change(move |t| {
            let Some(row) = chat_row(t, &chat)? else { return Ok(Err(NOT_HERE.into())) };
            if !is_member(t, &chat, user)? || row.closed || !owns_device(t, user, &device)? || !in_group(t, &chat, &device)? {
                return Ok(Err(NOT_HERE.into()));
            }
            if exists(t, "SELECT 1 FROM msg_log WHERE chat_id = ? AND uid = ?", [&chat, &message.uid])? {
                return Ok(Ok((Posted::Done, Vec::new())));
            }
            let people = members(t, &chat)?;
            if row.kind == "direct" {
                let Some(&other) = people.iter().find(|p| **p != user) else {
                    return Ok(Err("There's nobody else in this chat any more.".into()));
                };
                if blocked_between(t, user, other)? {
                    return Ok(Err("You can't message someone you've blocked, or who has blocked you.".into()));
                }
            }
            if message.epoch != row.epoch {
                return Ok(Ok((Posted::Stale, Vec::new())));
            }
            let (seq, now) = (next_seq(t, &chat)?, now_ms());
            t.execute(
                "INSERT INTO msg_log (chat_id, seq, at_ms, is_commit, user_id, device_id, uid, epoch, body) VALUES (?, ?, ?, 0, ?, ?, ?, ?, ?)",
                params![chat, seq, now, user, device, message.uid, message.epoch as i64, message.body.0],
            )?;
            t.execute(
                "INSERT INTO msg_history (user_id, chat_id, seq, at_ms, message, sealed) VALUES (?, ?, ?, ?, 0, ?)",
                params![user, chat, seq, now, message.copy.0],
            )?;
            // Writing means having read what came before.
            t.execute("UPDATE msg_members SET read_seq = max(read_seq, ?) WHERE chat_id = ? AND user_id = ?", params![seq, chat, user])?;
            Ok(Ok((Posted::Done, people)))
        })
        .await
    }

    pub async fn rejoin_chat(&self, user: i64, chat: String, device: String) -> Result<Vec<i64>, String> {
        self.run(move |c| {
            c.execute(
                "UPDATE msg_group SET rejoin = 1, welcome = NULL WHERE chat_id = ? AND device_id = ? AND user_id = ?",
                params![chat, device, user],
            )?;
            members(c, &chat)
        })
        .await
    }

    pub async fn leave_chat(&self, user: i64, chat: String, delete: bool) -> Result<Vec<i64>, String> {
        self.change(move |t| {
            let told = members(t, &chat)?;
            t.execute(
                "UPDATE msg_members SET left = 1, hidden = max(hidden, ?) WHERE chat_id = ? AND user_id = ?",
                params![delete, chat, user],
            )?;
            // Nothing more is delivered, and the others' browsers take these
            // out of the encrypted group.
            t.execute("UPDATE msg_group SET rejoin = 1, welcome = NULL WHERE chat_id = ? AND user_id = ?", params![chat, user])?;
            if delete {
                t.execute("DELETE FROM msg_history WHERE chat_id = ? AND user_id = ?", params![chat, user])?;
            }
            // Nobody is left to see it.
            if !exists(t, "SELECT 1 FROM msg_members WHERE chat_id = ? AND (left = 0 OR hidden = 0)", [&chat])? {
                t.execute("DELETE FROM msg_chats WHERE id = ?", [&chat])?;
            }
            Ok(Ok(told))
        })
        .await?
    }

    pub async fn in_chat(&self, user: i64, chat: String) -> Result<bool, String> {
        self.run(move |c| is_member(c, &chat, user)).await
    }

    // ---------------- Catching up ----------------

    pub async fn sync_messages(&self, user: i64, device: String, seen: BTreeMap<String, i64>) -> Result<Synced, String> {
        self.change(move |t| {
            let now = now_ms();
            if t.execute("UPDATE msg_devices SET seen_ms = ? WHERE id = ? AND user_id = ?", params![now, device, user])? == 0 {
                // The browser starts over when it hears this.
                return Ok(Err(UNKNOWN_DEVICE.into()));
            }
            t.execute("DELETE FROM msg_devices WHERE seen_ms < ?", [now - DEVICE_LIFETIME_MS])?;
            t.execute("DELETE FROM msg_packages WHERE created_ms < ?", [now - PACKAGE_LIFETIME_MS])?;
            for (chat, seq) in &seen {
                let moved = t.execute(
                    "UPDATE msg_group SET seen_seq = min(?1, (SELECT last_seq FROM msg_chats WHERE id = ?2)), welcome = NULL
                     WHERE chat_id = ?2 AND device_id = ?3 AND rejoin = 0 AND seen_seq <= ?1
                       AND (seen_seq < ?1 OR welcome IS NOT NULL AND joined_seq <= ?1)",
                    params![seq, chat, device],
                )?;
                if moved > 0 {
                    prune(t, chat)?;
                }
            }

            type Row = (String, String, bool, i64, bool, i64);
            let rows: Vec<Row> = t
                .prepare_cached(
                    "SELECT c.id, c.kind, c.closed, c.last_seq, m.left, m.read_seq FROM msg_members m JOIN msg_chats c ON c.id = m.chat_id
                     WHERE m.user_id = ? AND m.hidden = 0",
                )?
                .query_map([user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut chats = Vec::new();
            for (id, kind, closed, last_seq, left, read_seq) in rows {
                let group: Option<(i64, i64, Option<Vec<u8>>, Option<i64>)> = t
                    .prepare_cached("SELECT joined_seq, seen_seq, welcome, removed_seq FROM msg_group WHERE chat_id = ? AND device_id = ? AND rejoin = 0")?
                    .query_row([&id, &device], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                    .optional()?;
                let mut entries = Vec::new();
                let (mut welcome, mut inside) = (None, false);
                if let Some((joined, seen_seq, sealed, removed)) = group {
                    inside = removed.is_none();
                    welcome = sealed.map(|w| (joined, Blob(w)));
                    entries = t
                        .prepare_cached(
                            "SELECT seq, at_ms, is_commit, user_id, device_id, epoch, body, gone FROM msg_log
                             WHERE chat_id = ? AND seq > ? AND seq <= ? ORDER BY seq LIMIT ?",
                        )?
                        .query_map(params![id, seen_seq, removed.unwrap_or(i64::MAX), SYNC_BATCH + 1], |r| {
                            Ok(Entry {
                                seq: r.get(0)?,
                                at_ms: r.get(1)?,
                                commit: r.get(2)?,
                                user_id: r.get(3)?,
                                device: r.get(4)?,
                                epoch: r.get::<_, i64>(5)? as u64,
                                body: Blob(r.get(6)?),
                                gone: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
                            })
                        })?
                        .collect::<rusqlite::Result<_>>()?;
                }
                let more = entries.len() as i64 > SYNC_BATCH;
                entries.truncate(SYNC_BATCH as usize);
                let members = t
                    .prepare_cached("SELECT u.id, u.username FROM msg_members m JOIN users u ON u.id = m.user_id WHERE m.chat_id = ? AND m.left = 0 ORDER BY u.username")?
                    .query_map([&id], |r| Ok(Someone { user_id: r.get(0)?, username: r.get(1)? }))?
                    .collect::<rusqlite::Result<_>>()?;
                let devices = t
                    .prepare_cached("SELECT d.id, d.user_id FROM msg_members m JOIN msg_devices d ON d.user_id = m.user_id WHERE m.chat_id = ? AND m.left = 0")?
                    .query_map([&id], |r| Ok(DeviceRef { id: r.get(0)?, user_id: r.get(1)? }))?
                    .collect::<rusqlite::Result<_>>()?;
                let last = kept(t, "SELECT seq, at_ms, sealed FROM msg_history WHERE user_id = ?1 AND chat_id = ?2 ORDER BY seq DESC LIMIT 1", params![user, id])?.pop();
                let unread = t
                    .prepare_cached("SELECT count(*) FROM msg_history WHERE user_id = ? AND chat_id = ? AND message = 1 AND seq > ?")?
                    .query_row(params![user, id, read_seq], |r| r.get(0))?;
                chats.push(ChatSync {
                    gone: gone(t, &id)?,
                    kind: if kind == "direct" { ChatKind::Direct } else { ChatKind::Group },
                    id,
                    members,
                    devices,
                    welcome,
                    entries,
                    more,
                    last,
                    last_seq,
                    read_seq,
                    unread,
                    closed,
                    left,
                    inside,
                });
            }
            let packages = t.query_row("SELECT count(*) FROM msg_packages WHERE device_id = ? AND last_resort = 0", [&device], |r| r.get(0))?;
            let renew = !exists(
                t,
                "SELECT 1 FROM msg_packages WHERE device_id = ? AND last_resort = 1 AND created_ms > ?",
                params![device, now - RENEW_MS],
            )?;
            let blocked = t
                .prepare_cached("SELECT u.id, u.username FROM msg_blocks b JOIN users u ON u.id = b.blocked_id WHERE b.user_id = ? ORDER BY u.username")?
                .query_map([user], |r| Ok(Someone { user_id: r.get(0)?, username: r.get(1)? }))?
                .collect::<rusqlite::Result<_>>()?;
            let directory = t
                .query_row("SELECT version, sealed FROM msg_directory WHERE user_id = ?", [user], |r| Ok((r.get(0)?, Blob(r.get(1)?))))
                .optional()?;
            Ok(Ok(Synced { chats, packages, renew, blocked, directory }))
        })
        .await?
    }

    /// Returns whether anything was new.
    pub async fn keep_messages(&self, user: i64, chat: String, lines: Vec<KeepIn>) -> Result<bool, String> {
        if lines.len() > 2 * SYNC_BATCH as usize || lines.iter().any(|l| l.sealed.0.len() > MAX_MESSAGE_BYTES) {
            return Err(ODD.into());
        }
        self.change(move |t| {
            if !exists(t, "SELECT 1 FROM msg_members WHERE chat_id = ? AND user_id = ? AND hidden = 0", params![chat, user])? {
                return Ok(Ok(false));
            }
            let mut new = 0;
            for l in lines {
                // Only for something really in the log, with its time.
                new += t.execute(
                    "INSERT INTO msg_history (user_id, chat_id, seq, at_ms, message, lost, sealed)
                     SELECT ?1, chat_id, seq, at_ms, ?4, ?5, ?6 FROM msg_log WHERE chat_id = ?2 AND seq = ?3
                     ON CONFLICT DO UPDATE SET message = excluded.message, lost = excluded.lost, sealed = excluded.sealed
                     WHERE msg_history.lost = 1 AND excluded.lost = 0",
                    params![user, chat, l.seq, l.message, l.lost, l.sealed.0],
                )?;
            }
            Ok(Ok(new > 0))
        })
        .await?
    }

    pub async fn message_history(&self, user: i64, chat: String, before: Option<i64>, after: Option<i64>) -> Result<Vec<Kept>, String> {
        self.run(move |c| {
            if let Some(after) = after {
                return kept(
                    c,
                    "SELECT seq, at_ms, sealed FROM msg_history WHERE user_id = ? AND chat_id = ? AND seq > ? ORDER BY seq LIMIT 500",
                    params![user, chat, after],
                );
            }
            let mut lines = kept(
                c,
                "SELECT seq, at_ms, sealed FROM msg_history WHERE user_id = ? AND chat_id = ? AND seq < ? ORDER BY seq DESC LIMIT ?",
                params![user, chat, before.unwrap_or(i64::MAX), HISTORY_PAGE],
            )?;
            lines.reverse();
            Ok(lines)
        })
        .await
    }

    /// Returns whether it moved.
    pub async fn mark_read(&self, user: i64, chat: String, seq: i64) -> Result<bool, String> {
        self.run(move |c| {
            c.execute(
                "UPDATE msg_members SET read_seq = min(?1, (SELECT last_seq FROM msg_chats WHERE id = ?2))
                 WHERE chat_id = ?2 AND user_id = ?3 AND read_seq < min(?1, (SELECT last_seq FROM msg_chats WHERE id = ?2))",
                params![seq, chat, user],
            )
            .map(|n| n > 0)
        })
        .await
    }

    pub async fn save_directory(&self, user: i64, version: i64, sealed: Blob) -> Result<bool, String> {
        if sealed.0.len() > MAX_DIRECTORY_BYTES {
            return Err(ODD.into());
        }
        self.run(move |c| {
            c.execute(
                "INSERT INTO msg_directory (user_id, version, sealed) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET version = ?2, sealed = ?3 WHERE msg_directory.version = ?2 - 1",
                params![user, version, sealed.0],
            )
            .map(|n| n > 0)
        })
        .await
    }

    // ---------------- Blocks and reports ----------------

    pub async fn block_person(&self, user: i64, other: i64, block: bool) -> Result<(), String> {
        self.run(move |c| {
            if block {
                c.execute(
                    "INSERT OR IGNORE INTO msg_blocks (user_id, blocked_id) SELECT ?1, id FROM users WHERE id = ?2 AND id <> ?1",
                    [user, other],
                )?;
            } else {
                c.execute("DELETE FROM msg_blocks WHERE user_id = ? AND blocked_id = ?", [user, other])?;
            }
            Ok(())
        })
        .await
    }

    pub async fn report_person(&self, user: i64, about: i64, reason: String, lines: Vec<ReportLine>) -> Result<Result<(), String>, String> {
        let reason: String = reason.trim().chars().take(MAX_REASON_CHARS).collect();
        let lines = serde_json::to_string(&lines).map_err(|e| e.to_string())?;
        if lines.len() > MAX_MESSAGE_BYTES {
            return Ok(Err("That's too many messages for one report.".into()));
        }
        self.run(move |c| {
            if !chat_mates_ever(c, user)?.contains(&about) || about == user {
                return Ok(Err("You can only report someone you've been in a chat with.".into()));
            }
            c.execute(
                "INSERT INTO msg_reports (at_ms, reporter_id, about_id, reason, lines) VALUES (?, ?, ?, ?, ?)",
                params![now_ms(), user, about, reason, lines],
            )?;
            Ok(Ok(()))
        })
        .await
    }

    pub async fn message_reports(&self) -> Result<Vec<Report>, String> {
        self.run(move |c| {
            c.prepare(
                "SELECT r.id, r.at_ms, a.username, b.username, r.reason, r.lines FROM msg_reports r
                 JOIN users a ON a.id = r.reporter_id JOIN users b ON b.id = r.about_id ORDER BY r.id DESC LIMIT 200",
            )?
            .query_map([], |r| {
                Ok(Report {
                    id: r.get(0)?,
                    at_ms: r.get(1)?,
                    from: r.get(2)?,
                    about: r.get(3)?,
                    reason: r.get(4)?,
                    lines: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                })
            })?
            .collect()
        })
        .await
    }

    pub async fn close_report(&self, id: i64) -> Result<(), String> {
        self.run(move |c| c.execute("DELETE FROM msg_reports WHERE id = ?", [id]).map(|_| ())).await
    }
}

fn chat_mates_ever(c: &Connection, user: i64) -> rusqlite::Result<Vec<i64>> {
    ids(c, "SELECT b.user_id FROM msg_members a JOIN msg_members b USING (chat_id) WHERE a.user_id = ?", [user])
}

fn kept(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<Kept>> {
    c.prepare_cached(sql)?.query_map(p, |r| Ok(Kept { seq: r.get(0)?, at_ms: r.get(1)?, sealed: Blob(r.get(2)?) }))?.collect()
}

fn insert_packages(t: &Transaction, device: &str, packages: &[Blob], last_resort: Option<&Blob>) -> rusqlite::Result<()> {
    if last_resort.is_some() {
        t.execute("DELETE FROM msg_packages WHERE device_id = ? AND last_resort = 1", [device])?;
    }
    let all = packages.iter().map(|p| (p, false)).chain(last_resort.map(|p| (p, true)));
    for (package, last) in all {
        t.execute(
            "INSERT INTO msg_packages (device_id, body, last_resort, created_ms) VALUES (?, ?, ?, ?)",
            params![device, package.0, last, now_ms()],
        )?;
    }
    Ok(())
}
