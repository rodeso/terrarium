//! Messages: what the browser and the server say to each other.
//!
//! The server is only a relay. It sees who is in which chat, when messages
//! are sent and how big they are, but every message, chat name and copy of
//! the history arrives sealed (see `e2ee.rs`). `relay.rs` is the server's
//! side, `messenger.rs` the browser's.

use crate::e2ee::ChatKind;
use crate::vault::{b64, unb64};
use leptos::prelude::*;
use leptos::server_fn::codec::Json;
use serde::{Deserialize, Serialize};

/// Most people in one group.
pub const MAX_PEOPLE: usize = 50;
/// One-time key packages each device keeps on the server.
pub const PACKAGES: usize = 20;
/// Entries per chat in one answer to [`sync_messages`].
pub const SYNC_BATCH: i64 = 200;
/// The relay's answer to a browser it doesn't know (any more).
/// The account's messages key isn't the one this browser has.
pub const KEY_REPLACED: &str = "Your messages key has changed. Reload the page and enter your password.";
/// Lines loaded at once for a search.
pub const SEARCH_PAGE: usize = 500;

/// What the assistant in the Chat app wants to know from the reader's
/// messages. Only their browser can look, so it's sent there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FindMessages {
    /// Empty for the most recent ones.
    pub words: String,
    /// Someone's name or a chat's, or empty.
    pub person: String,
    pub since_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// How many chats could be searched.
    pub chats: usize,
    /// How many messages matched, of those in `lines`.
    pub found: usize,
    /// Matches and what was said around them, by chat, oldest first.
    pub lines: Vec<FoundLine>,
    /// There was more than fits.
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FoundLine {
    pub chat_id: String,
    pub chat: String,
    pub name: String,
    pub at_ms: i64,
    pub text: String,
    pub assistant: bool,
}

pub const UNKNOWN_DEVICE: &str = "This browser was signed out of Messages.";
/// Longest explanation in a report.
pub const MAX_REASON_CHARS: usize = 1000;

/// Bytes, sent as base64 text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blob(pub Vec<u8>);

impl Serialize for Blob {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&b64(&self.0))
    }
}
impl<'de> Deserialize<'de> for Blob {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        unb64(&text).map(Blob).ok_or_else(|| serde::de::Error::custom("not base64"))
    }
}

/// The account's messages key as the server has it: wrapped by a key only
/// the password gives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WrappedKey {
    /// Names the key without revealing it.
    pub id: String,
    pub wrapped: Blob,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnAccount {
    pub user_id: i64,
    pub username: String,
    pub key: Option<WrappedKey>,
}

/// A browser signing up to receive messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewDevice {
    pub id: String,
    /// The messages key it belongs to.
    pub key_id: String,
    pub packages: Vec<Blob>,
    pub last_resort: Blob,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Someone {
    pub user_id: i64,
    pub username: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRef {
    pub id: String,
    pub user_id: i64,
}

/// A device's key package, taken to add it to a chat.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Claimed {
    pub device: DeviceRef,
    pub package: Blob,
}

/// A change to a chat's members or settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommitIn {
    /// Chosen by the browser, so a repeated request counts once.
    pub uid: String,
    pub epoch: u64,
    pub commit: Blob,
    pub welcome: Option<Blob>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub people_added: Vec<i64>,
    pub people_removed: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageIn {
    pub uid: String,
    pub epoch: u64,
    pub body: Blob,
    /// The sender's own copy for their history, as nobody can decrypt what
    /// they sent themselves.
    pub copy: Blob,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Posted {
    Done,
    /// The chat has changed since; catch up and try again.
    Stale,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Created {
    Done,
    /// The two already have a chat.
    Exists(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: i64,
    pub at_ms: i64,
    pub commit: bool,
    pub user_id: i64,
    pub device: String,
    pub epoch: u64,
    pub body: Blob,
    /// For commits: removed devices that no longer belonged to the chat.
    pub gone: Vec<String>,
}

/// One line of the reader's own history, sealed with their messages key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub seq: i64,
    pub at_ms: i64,
    pub sealed: Blob,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeepIn {
    pub seq: i64,
    /// Counts as unread until seen.
    pub message: bool,
    /// Couldn't be decrypted; replaced if another browser manages.
    pub lost: bool,
    pub sealed: Blob,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatSync {
    pub id: String,
    pub kind: ChatKind,
    /// Everyone who belongs here now.
    pub members: Vec<Someone>,
    /// All their browsers.
    pub devices: Vec<DeviceRef>,
    /// Browsers still in the encrypted group that shouldn't be.
    pub gone: Vec<String>,
    /// For a browser that was just let in.
    pub welcome: Option<(i64, Blob)>,
    pub entries: Vec<Entry>,
    pub more: bool,
    /// The newest line of the reader's history.
    pub last: Option<Kept>,
    pub last_seq: i64,
    pub read_seq: i64,
    pub unread: i64,
    /// Replaced by a fresh chat.
    pub closed: bool,
    /// The reader left or was removed.
    pub left: bool,
    /// This browser is in the encrypted group.
    pub inside: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Synced {
    pub chats: Vec<ChatSync>,
    /// One-time key packages left on the server.
    pub packages: i64,
    /// The reusable one is getting old.
    pub renew: bool,
    pub blocked: Vec<Someone>,
    pub directory: Option<(i64, Blob)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageDevice {
    pub id: String,
    pub label: String,
    pub created_ms: i64,
    pub seen_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportLine {
    pub at_ms: i64,
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub id: i64,
    pub at_ms: i64,
    pub from: String,
    pub about: String,
    pub reason: String,
    pub lines: Vec<ReportLine>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskLine {
    pub name: String,
    pub text: String,
    pub assistant: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub text: String,
    /// The model, and who runs it.
    pub model: String,
}

// ======================================================================
// Server functions
// ======================================================================

/// The signed-in user and the app's state, with a rate limit applied.
#[cfg(feature = "ssr")]
async fn enter(
    what: &'static str,
    most: usize,
    seconds: u64,
) -> Result<(actix_web::web::Data<crate::server::AppState>, crate::accounts::User), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.relay.limit(user.id, what, most, seconds).map_err(ServerFnError::new)?;
    Ok((state, user))
}

#[server(prefix = "/api/messages", endpoint = "account")]
pub async fn messages_account() -> Result<OwnAccount, ServerFnError> {
    let (state, user) = enter("account", 60, 60).await?;
    let key = state.db.message_key(user.id).await.map_err(ServerFnError::new)?;
    Ok(OwnAccount { user_id: user.id, username: user.username, key })
}

/// Stores the messages key, wrapped. `replaces` is the key it takes the
/// place of; with a different key, everything sealed with the old one goes.
#[server(prefix = "/api/messages", endpoint = "set_key", input = Json)]
pub async fn set_messages_key(key: WrappedKey, replaces: Option<String>) -> Result<(), ServerFnError> {
    let (state, user) = enter("set_key", 20, 600).await?;
    let told = state.db.set_message_key(user.id, key, replaces).await.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(())
}

#[server(prefix = "/api/messages", endpoint = "add_device", input = Json)]
pub async fn add_message_device(device: NewDevice) -> Result<(), ServerFnError> {
    let (state, user) = enter("add_device", 20, 600).await?;
    let req = crate::accounts::request().await?;
    let label = crate::accounts::device_label(&crate::accounts::user_agent(&req));
    let told = state.db.add_message_device(user.id, device, label).await.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(())
}

#[server(prefix = "/api/messages", endpoint = "packages", input = Json)]
pub async fn add_key_packages(device: String, packages: Vec<Blob>, last_resort: Option<Blob>) -> Result<(), ServerFnError> {
    let (state, user) = enter("packages", 60, 600).await?;
    state.db.add_key_packages(user.id, device, packages, last_resort).await.map_err(ServerFnError::new)
}

#[server(prefix = "/api/messages", endpoint = "devices")]
pub async fn message_devices() -> Result<Vec<MessageDevice>, ServerFnError> {
    let (state, user) = enter("devices", 60, 60).await?;
    state.db.message_devices(user.id).await.map_err(ServerFnError::new)
}

#[server(prefix = "/api/messages", endpoint = "remove_device")]
pub async fn remove_message_device(id: String) -> Result<(), ServerFnError> {
    let (state, user) = enter("remove_device", 30, 60).await?;
    let told = state.db.remove_message_device(user.id, id).await.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(())
}

/// Everything new for this browser. `seen` says how far it has got in each
/// chat. Runs in the background, so it doesn't keep a session alive.
#[server(prefix = "/api/background", endpoint = "sync", input = Json)]
pub async fn sync_messages(device: String, seen: std::collections::BTreeMap<String, i64>) -> Result<Synced, ServerFnError> {
    let (state, user) = enter("sync", 600, 60).await?;
    state.db.sync_messages(user.id, device, seen).await.map_err(ServerFnError::new)
}

/// Adds decrypted messages, sealed again, to the reader's history.
#[server(prefix = "/api/background", endpoint = "keep", input = Json)]
pub async fn keep_messages(chat: String, lines: Vec<KeepIn>) -> Result<(), ServerFnError> {
    let (state, user) = enter("keep", 600, 60).await?;
    if state.db.keep_messages(user.id, chat, lines).await.map_err(ServerFnError::new)? {
        state.relay.poke(&[user.id]);
    }
    Ok(())
}

/// Up to 60 lines before `before`, or the newest; with `many`, for searching,
/// up to 500.
#[server(prefix = "/api/background", endpoint = "history", input = Json)]
pub async fn message_history(chat: String, before: Option<i64>, #[server(default)] many: bool) -> Result<Vec<Kept>, ServerFnError> {
    let (state, user) = enter("history", 600, 60).await?;
    state.db.message_history(user.id, chat, before, if many { SEARCH_PAGE } else { 60 } as i64).await.map_err(ServerFnError::new)
}

#[server(prefix = "/api/messages", endpoint = "find")]
pub async fn find_person(username: String) -> Result<Someone, ServerFnError> {
    let (state, user) = enter("find", 20, 60).await?;
    state.db.find_person(user.id, username).await.map_err(ServerFnError::new)?.map_err(ServerFnError::new)
}

/// Takes one key package from each of these people's browsers, or from the
/// browsers named.
#[server(prefix = "/api/messages", endpoint = "claim", input = Json)]
pub async fn claim_packages(people: Vec<i64>, devices: Vec<String>) -> Result<Vec<Claimed>, ServerFnError> {
    let (state, user) = enter("claim", 120, 60).await?;
    state.db.claim_packages(user.id, people, devices).await.map_err(ServerFnError::new)
}

/// Starts a chat with its first change. `fresh` replaces a chat for two
/// that can't go on.
#[server(prefix = "/api/messages", endpoint = "create", input = Json)]
pub async fn create_chat(chat: String, kind: ChatKind, device: String, commit: CommitIn, fresh: bool) -> Result<Created, ServerFnError> {
    let (state, user) = enter("create", 20, 600).await?;
    let (created, told) =
        state.db.create_chat(user.id, chat, kind, device, commit, fresh).await.map_err(ServerFnError::new)?.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(created)
}

#[server(prefix = "/api/messages", endpoint = "commit", input = Json)]
pub async fn commit_change(chat: String, device: String, commit: CommitIn) -> Result<Posted, ServerFnError> {
    let (state, user) = enter("commit", 60, 60).await?;
    let (posted, told) = state.db.commit_change(user.id, chat, device, commit).await.map_err(ServerFnError::new)?.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(posted)
}

#[server(prefix = "/api/messages", endpoint = "post", input = Json)]
pub async fn post_message(chat: String, device: String, message: MessageIn) -> Result<Posted, ServerFnError> {
    let (state, user) = enter("post", 60, 60).await?;
    let (posted, told) = state.db.post_message(user.id, chat, device, message).await.map_err(ServerFnError::new)?.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(posted)
}

/// This browser can't follow a chat any more; ask the others to let it in
/// again.
#[server(prefix = "/api/messages", endpoint = "rejoin", input = Json)]
pub async fn rejoin_chat(chat: String, device: String) -> Result<(), ServerFnError> {
    let (state, user) = enter("rejoin", 30, 600).await?;
    let told = state.db.rejoin_chat(user.id, chat, device).await.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(())
}

#[server(prefix = "/api/messages", endpoint = "read", input = Json)]
pub async fn mark_read(chat: String, seq: i64) -> Result<(), ServerFnError> {
    let (state, user) = enter("read", 240, 60).await?;
    if state.db.mark_read(user.id, chat, seq).await.map_err(ServerFnError::new)? {
        state.relay.poke(&[user.id]);
    }
    Ok(())
}

/// Leaves a chat. With `delete`, the reader's history of it goes too.
#[server(prefix = "/api/messages", endpoint = "leave", input = Json)]
pub async fn leave_chat(chat: String, delete: bool) -> Result<(), ServerFnError> {
    let (state, user) = enter("leave", 60, 60).await?;
    let told = state.db.leave_chat(user.id, chat, delete).await.map_err(ServerFnError::new)?;
    state.relay.poke(&told);
    Ok(())
}

#[server(prefix = "/api/messages", endpoint = "block", input = Json)]
pub async fn block_person(user_id: i64, block: bool) -> Result<(), ServerFnError> {
    let (state, user) = enter("block", 60, 60).await?;
    state.db.block_person(user.id, user_id, block).await.map_err(ServerFnError::new)?;
    state.relay.poke(&[user.id]);
    Ok(())
}

/// Tells the admin about someone. The messages in it are readable by the
/// admin; the reporter's browser chose and decrypted them.
#[server(prefix = "/api/messages", endpoint = "report", input = Json)]
pub async fn report_person(user_id: i64, reason: String, lines: Vec<ReportLine>) -> Result<(), ServerFnError> {
    let (state, user) = enter("report", 5, 3600).await?;
    state.db.report_person(user.id, user_id, reason, lines).await.map_err(ServerFnError::new)?.map_err(ServerFnError::new)
}

#[server(prefix = "/api/messages", endpoint = "reports")]
pub async fn message_reports() -> Result<Vec<Report>, ServerFnError> {
    let (state, user) = enter("reports", 60, 60).await?;
    if !state.accounts.is_admin(&state.db, &user).await.map_err(|e| ServerFnError::new(e.0))? {
        return Ok(Vec::new());
    }
    state.db.message_reports().await.map_err(ServerFnError::new)
}

#[server(prefix = "/api/messages", endpoint = "close_report")]
pub async fn close_report(id: i64) -> Result<(), ServerFnError> {
    let (state, user) = enter("reports", 60, 60).await?;
    if !state.accounts.is_admin(&state.db, &user).await.map_err(|e| ServerFnError::new(e.0))? {
        return Err(ServerFnError::new("Only the admin can do that."));
    }
    state.db.close_report(id).await.map_err(ServerFnError::new)
}

/// Saves the reader's address book, sealed, unless another browser saved a
/// newer one. Returns whether it was saved.
#[server(prefix = "/api/background", endpoint = "directory", input = Json)]
pub async fn save_directory(version: i64, sealed: Blob) -> Result<bool, ServerFnError> {
    let (state, user) = enter("directory", 120, 60).await?;
    state.db.save_directory(user.id, version, sealed).await.map_err(ServerFnError::new)
}

/// What the reader's browser found for the assistant in the Chat app, or
/// None if it couldn't look. `id` says which search it answers.
#[server(prefix = "/api/messages", endpoint = "found", input = Json)]
pub async fn found_messages(id: String, found: Option<Found>) -> Result<(), ServerFnError> {
    let (state, user) = enter("found", 60, 60).await?;
    state.found_messages(user.id, &id, found);
    Ok(())
}

/// Asks the reader's model about a chat everyone opened to the assistant.
/// Nothing is stored.
#[server(prefix = "/api/messages", endpoint = "ask", input = Json)]
pub async fn ask_about_chat(chat: String, lines: Vec<AskLine>, question: String) -> Result<Answer, ServerFnError> {
    let (state, user) = enter("ask", 10, 60).await?;
    if !state.db.in_chat(user.id, chat).await.map_err(ServerFnError::new)? {
        return Err(ServerFnError::new("You're not in that chat."));
    }
    crate::server::answer_chat(&state, user.owner(), lines, question).await.map_err(ServerFnError::new)
}
