//! Messages in the browser: keeps the keys, runs the engine (`engine.rs`)
//! against the server, listens for news, and holds what the Messages window
//! shows.
//!
//! **Where things are kept.** The messages key is in localStorage from
//! signing in until locking, as it can't be asked for after a page load. The
//! encryption state is in IndexedDB, sealed with that key, and stays when
//! Terrarium is locked, so messages that arrive meanwhile can still be read.
//!
//! **Several tabs** share that state. Each saved state has a number, and
//! saving succeeds only on top of the one that was loaded; a tab that lost
//! the race starts its action over. (Web Locks would do too, but browsers
//! have them only on HTTPS and localhost.)

use crate::chat::error_text;
use crate::e2ee::{AccountKey, Body, Content, Item};
use crate::engine::{ChatView, Engine, Link, Overview, open_line};
use crate::messaging::*;
use crate::recall::{self, Source};
use crate::vault::{Key, b64, random_bytes, unb64};
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use wasm_bindgen::prelude::*;

/// Said when another tab saved first.
const CONFLICT: &str = "\0conflict";
const PAGE: usize = 60;
/// Most lines looked through in one search, newest first in each chat.
const MAX_SEARCHED: usize = 10_000;
const OPAQUE_STORAGE: &str =
    "This browser doesn't let Terrarium store data, so Messages can't keep its keys. Private windows often block it.";

// ======================================================================
// Storage in the browser
// ======================================================================

fn local() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}
fn key_name(user_id: i64) -> String {
    format!("messages-key/{user_id}")
}
fn local_key(user_id: i64) -> Option<AccountKey> {
    let text = local()?.get_item(&key_name(user_id)).ok()??;
    AccountKey::from_slice(&unb64(&text)?)
}
fn keep_key(user_id: i64, key: &AccountKey) {
    if let Some(storage) = local() {
        let _ = storage.set_item(&key_name(user_id), &b64(key.bytes()));
    }
}

/// Removes every messages key from this browser, on locking or when the
/// session is over. The password brings it back.
pub fn forget_keys() {
    let Some(storage) = local() else { return };
    let names: Vec<String> = (0..storage.length().unwrap_or(0)).filter_map(|i| storage.key(i).ok().flatten()).collect();
    for name in names.iter().filter(|n| n.starts_with("messages-key/")) {
        let _ = storage.remove_item(name);
    }
}

fn js_error(e: JsValue) -> String {
    log::warn(&e);
    OPAQUE_STORAGE.into()
}
mod log {
    pub fn warn(e: &wasm_bindgen::JsValue) {
        leptos::logging::warn!("Messages: {e:?}");
    }
}

/// Waits for one of a JS object's callbacks.
async fn wait(set: impl FnOnce(&js_sys::Function, &js_sys::Function)) -> Result<JsValue, JsValue> {
    let mut set = Some(set);
    let promise = js_sys::Promise::new(&mut |ok, fail| {
        if let Some(set) = set.take() {
            set(&ok, &fail);
        }
    });
    wasm_bindgen_futures::JsFuture::from(promise).await
}

const STORE: &str = "state";

async fn database() -> Result<web_sys::IdbDatabase, JsValue> {
    let factory = window().indexed_db()?.ok_or("no IndexedDB")?;
    let request = factory.open_with_u32("terrarium-messages", 1)?;
    let opening = request.clone();
    let upgrade = Closure::once_into_js(move || {
        if let Ok(db) = opening.result().and_then(|r| r.dyn_into::<web_sys::IdbDatabase>()) {
            let _ = db.create_object_store(STORE);
        }
    });
    request.set_onupgradeneeded(Some(upgrade.unchecked_ref()));
    wait(|ok, fail| {
        request.set_onsuccess(Some(ok));
        request.set_onerror(Some(fail));
        request.set_onblocked(Some(fail));
    })
    .await?;
    request.result()?.dyn_into()
}

/// A stored state: [its number, the sealed bytes].
fn numbered(value: &JsValue) -> Option<(f64, Vec<u8>)> {
    let pair = value.dyn_ref::<js_sys::Array>()?;
    Some((pair.get(0).as_f64()?, pair.get(1).dyn_into::<js_sys::Uint8Array>().ok()?.to_vec()))
}

async fn load_state(user_id: i64) -> Result<Option<(f64, Vec<u8>)>, JsValue> {
    let db = database().await?;
    let store = db.transaction_with_str(STORE)?.object_store(STORE)?;
    let request = store.get(&JsValue::from_f64(user_id as f64))?;
    let result = wait(|ok, fail| {
        request.set_onsuccess(Some(ok));
        request.set_onerror(Some(fail));
    })
    .await;
    db.close();
    result?;
    Ok(numbered(&request.result()?))
}

/// Saves as number `after + 1`, if `after` is still the newest (0: none is
/// stored). Returns whether it did.
async fn save_state(user_id: i64, after: f64, sealed: &[u8]) -> Result<bool, JsValue> {
    let db = database().await?;
    let transaction = db.transaction_with_str_and_mode(STORE, web_sys::IdbTransactionMode::Readwrite)?;
    let store = transaction.object_store(STORE)?;
    let id = JsValue::from_f64(user_id as f64);
    let request = store.get(&id)?;
    let value = js_sys::Array::of2(&JsValue::from_f64(after + 1.0), &js_sys::Uint8Array::from(sealed));
    let saved = Rc::new(Cell::new(false));
    // Reading and writing in one transaction, so no tab gets in between.
    let (reading, done) = (request.clone(), saved.clone());
    let check = Closure::once_into_js(move || {
        let newest = reading.result().ok().and_then(|r| numbered(&r)).map_or(0.0, |(n, _)| n);
        if newest == after && store.put_with_key(&value, &id).is_ok() {
            done.set(true);
        }
    });
    request.set_onsuccess(Some(check.unchecked_ref()));
    let result = wait(|ok, fail| {
        transaction.set_oncomplete(Some(ok));
        transaction.set_onerror(Some(fail));
        transaction.set_onabort(Some(fail));
    })
    .await;
    db.close();
    result?;
    Ok(saved.get())
}

async fn delete_state(user_id: i64) -> Result<(), JsValue> {
    let db = database().await?;
    let transaction = db.transaction_with_str_and_mode(STORE, web_sys::IdbTransactionMode::Readwrite)?;
    transaction.object_store(STORE)?.delete(&JsValue::from_f64(user_id as f64))?;
    let result = wait(|ok, fail| {
        transaction.set_oncomplete(Some(ok));
        transaction.set_onerror(Some(fail));
        transaction.set_onabort(Some(fail));
    })
    .await;
    db.close();
    result.map(|_| ())
}

async fn sleep(ms: u32) {
    let _ = wait(|ok, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(ok, ms as i32);
    })
    .await;
}

// ======================================================================
// The server, for the engine
// ======================================================================

pub struct Server {
    user_id: i64,
    /// The number of the state this action started from, or saved last.
    version: Cell<f64>,
}

impl Link for Server {
    async fn add_device(&self, device: NewDevice) -> Result<(), String> {
        add_message_device(device).await.map_err(error_text)
    }
    async fn add_packages(&self, device: &str, packages: Vec<Blob>, last_resort: Option<Blob>) -> Result<(), String> {
        add_key_packages(device.into(), packages, last_resort).await.map_err(error_text)
    }
    async fn sync(&self, device: &str, seen: BTreeMap<String, i64>) -> Result<Synced, String> {
        sync_messages(device.into(), seen).await.map_err(error_text)
    }
    async fn keep(&self, chat: &str, lines: Vec<KeepIn>) -> Result<(), String> {
        keep_messages(chat.into(), lines).await.map_err(error_text)
    }
    async fn claim(&self, people: Vec<i64>, devices: Vec<String>) -> Result<Vec<Claimed>, String> {
        claim_packages(people, devices).await.map_err(error_text)
    }
    async fn create(&self, chat: &str, kind: crate::e2ee::ChatKind, device: &str, commit: CommitIn, fresh: bool) -> Result<Created, String> {
        create_chat(chat.into(), kind, device.into(), commit, fresh).await.map_err(error_text)
    }
    async fn commit(&self, chat: &str, device: &str, commit: CommitIn) -> Result<Posted, String> {
        commit_change(chat.into(), device.into(), commit).await.map_err(error_text)
    }
    async fn post(&self, chat: &str, device: &str, message: MessageIn) -> Result<Posted, String> {
        post_message(chat.into(), device.into(), message).await.map_err(error_text)
    }
    async fn rejoin(&self, chat: &str, device: &str) -> Result<(), String> {
        rejoin_chat(chat.into(), device.into()).await.map_err(error_text)
    }
    async fn save_directory(&self, version: i64, sealed: Blob) -> Result<bool, String> {
        save_directory(version, sealed).await.map_err(error_text)
    }
    async fn save(&self, sealed: Vec<u8>) -> Result<(), String> {
        let after = self.version.get();
        if !save_state(self.user_id, after, &sealed).await.map_err(js_error)? {
            return Err(CONFLICT.into());
        }
        self.version.set(after + 1.0);
        Ok(())
    }
}

thread_local! {
    /// One action at a time in this tab.
    static TURN: Rc<futures::lock::Mutex<()>> = Rc::default();
    /// The live connection, kept so it can be replaced.
    static SOCKET: std::cell::RefCell<Option<web_sys::WebSocket>> = const { std::cell::RefCell::new(None) };
}

/// Runs one action on this browser's saved state, signing the browser up
/// first if it's new.
async fn with_engine<T>(user_id: i64, username: &str, action: impl AsyncFn(&mut Engine<Server>) -> Result<T, String>) -> Result<T, String> {
    let turn = TURN.with(Rc::clone);
    let _turn = turn.lock().await;
    let mut unknown = 0;
    let mut result = Err(CONFLICT.into());
    for attempt in 0..12u32 {
        if attempt > 0 {
            sleep(40 * attempt + random_bytes::<1>()[0] as u32).await;
        }
        let key = local_key(user_id).ok_or(NO_KEY)?;
        let saved = load_state(user_id).await.map_err(js_error)?;
        let version = saved.as_ref().map_or(0.0, |(n, _)| *n);
        let link = || Server { user_id, version: Cell::new(version) };
        let engine = match saved.and_then(|(_, sealed)| Engine::load(link(), key.clone(), user_id, &sealed)) {
            Some(engine) => Ok(engine),
            None => Engine::enroll(link(), key, user_id, username).await,
        };
        result = match engine {
            Ok(mut engine) => action(&mut engine).await,
            Err(e) => Err(e),
        };
        match &result {
            Err(e) if e == CONFLICT => {}
            // Signed out of Messages from elsewhere, or another tab is just
            // signing this browser up. Wait a little, then start over.
            Err(e) if e == UNKNOWN_DEVICE && unknown < 3 => {
                unknown += 1;
                if unknown > 1 {
                    delete_state(user_id).await.map_err(js_error)?;
                } else {
                    sleep(1500).await;
                }
            }
            _ => break,
        }
    }
    result.map_err(|e| if e == CONFLICT { "Another tab is busy with Messages. Try again.".into() } else { e })
}

const NO_KEY: &str = "\0nokey";

/// After signing in, or when Messages asks for the password: gets the
/// messages key, making one the first time. `password_key` never leaves the
/// browser. Returns false if the key can't be opened with it, which happens
/// when the password was replaced with the recovery key.
pub async fn unlock(password_key: &Key) -> Result<bool, String> {
    let account = messages_account().await.map_err(error_text)?;
    let key = match account.key {
        Some(stored) => match AccountKey::unwrap(password_key, &stored.wrapped.0) {
            Some(key) => key,
            None => return Ok(false),
        },
        None => {
            let key = AccountKey::random();
            set_messages_key(wrapped(&key, password_key), None).await.map_err(error_text)?;
            key
        }
    };
    keep_key(account.user_id, &key);
    Ok(true)
}

/// Replaces a messages key nobody can open any more. Earlier messages go.
pub async fn start_over(password_key: &Key) -> Result<(), String> {
    let account = messages_account().await.map_err(error_text)?;
    let key = AccountKey::random();
    set_messages_key(wrapped(&key, password_key), account.key.map(|k| k.id)).await.map_err(error_text)?;
    keep_key(account.user_id, &key);
    Ok(())
}

fn wrapped(key: &AccountKey, password_key: &Key) -> WrappedKey {
    WrappedKey { id: key.id(), wrapped: Blob(key.wrap(password_key)) }
}

/// The messages key wrapped for a new password, to send along when changing
/// it. `old` opens the current one if this browser doesn't have it.
pub async fn rewrap(new: &Key) -> Result<Option<WrappedKey>, String> {
    let account = messages_account().await.map_err(error_text)?;
    let Some(stored) = account.key else { return Ok(None) };
    match local_key(account.user_id).filter(|k| k.id() == stored.id) {
        Some(key) => Ok(Some(wrapped(&key, new))),
        None => Err("Open Messages and enter your password there first, so your messages can move to the new password.".into()),
    }
}

// ======================================================================
// What the window shows
// ======================================================================

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Starting,
    /// The key isn't in this browser; the password gets it.
    Locked,
    Ready,
    Failed(String),
}

/// A message on its way.
#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub uid: String,
    pub chat: String,
    pub text: String,
    /// The assistant answers it once it's sent.
    ask: bool,
    /// The server has it; shown until the chat itself shows it.
    sent: bool,
    /// Why it didn't go.
    pub failed: Option<String>,
}

#[derive(Clone, Copy)]
pub struct Messenger {
    pub status: RwSignal<Status>,
    pub me: RwSignal<(i64, String)>,
    pub overview: RwSignal<Overview>,
    /// The chat whose lines are loaded.
    pub open: RwSignal<Option<String>>,
    pub items: RwSignal<BTreeMap<i64, Item>>,
    /// There may be lines before the first one.
    pub earlier: RwSignal<bool>,
    pub outgoing: RwSignal<Vec<Outgoing>>,
    pub drafts: RwSignal<HashMap<String, String>>,
    /// The chat whose question the assistant is answering.
    pub asking: RwSignal<Option<String>>,
    /// Connected, or not (yet). News still comes, only later.
    pub live: RwSignal<bool>,
    started: StoredValue<bool>,
    sending: StoredValue<bool>,
    refreshing: StoredValue<bool>,
    again: StoredValue<bool>,
    retry_ms: StoredValue<u32>,
}

impl Default for Messenger {
    fn default() -> Self {
        Self::new()
    }
}

impl Messenger {
    pub fn new() -> Self {
        Self {
            status: RwSignal::new(Status::Starting),
            me: RwSignal::new((0, String::new())),
            overview: RwSignal::new(Overview::default()),
            open: RwSignal::new(None),
            items: RwSignal::new(BTreeMap::new()),
            earlier: RwSignal::new(false),
            outgoing: RwSignal::new(Vec::new()),
            drafts: RwSignal::new(HashMap::new()),
            asking: RwSignal::new(None),
            live: RwSignal::new(false),
            started: StoredValue::new(false),
            sending: StoredValue::new(false),
            refreshing: StoredValue::new(false),
            again: StoredValue::new(false),
            retry_ms: StoredValue::new(2000),
        }
    }

    pub fn unread(&self) -> i64 {
        self.overview.with(|o| {
            let blocked = |c: &ChatView| c.kind == crate::e2ee::ChatKind::Direct && c.people.iter().any(|p| o.blocked.iter().any(|b| b.user_id == p.user_id));
            o.chats.iter().filter(|c| !blocked(c)).map(|c| c.unread).sum()
        })
    }

    pub fn chat(&self, id: &str) -> Option<ChatView> {
        self.overview.with(|o| o.chats.iter().find(|c| c.id == id).cloned())
    }

    /// Starts receiving, once the desktop is up. Later calls do nothing.
    pub fn start(self) {
        if self.started.get_value() {
            return;
        }
        self.started.set_value(true);
        spawn_local(async move {
            self.begin().await;
            loop {
                // Only a safety net: news normally comes over the live
                // connection.
                sleep(60_000).await;
                if self.status.get_untracked() == Status::Ready && !self.live.get_untracked() && !document().hidden() {
                    self.refresh().await;
                }
            }
        });
        let look = move |_: web_sys::Event| {
            if !document().hidden() && self.status.get_untracked() == Status::Ready {
                if !self.live.get_untracked() {
                    self.connect();
                }
                spawn_local(self.refresh());
            }
        };
        let look = Closure::<dyn Fn(web_sys::Event)>::new(look).into_js_value();
        let _ = document().add_event_listener_with_callback("visibilitychange", look.unchecked_ref());
        let _ = window().add_event_listener_with_callback("online", look.unchecked_ref());
    }

    /// Reads the account and catches up; also after entering the password.
    pub async fn begin(self) {
        match messages_account().await {
            Err(e) => self.status.set(Status::Failed(error_text(e))),
            Ok(account) => {
                self.me.set((account.user_id, account.username));
                let ours = local_key(account.user_id).map(|k| k.id());
                if ours.is_none() || ours != account.key.map(|k| k.id) {
                    self.status.set(Status::Locked);
                    return;
                }
                self.refresh().await;
                self.connect();
            }
        }
    }

    /// Runs an action and shows how things stand after it.
    pub async fn act<T>(self, action: impl AsyncFn(&mut Engine<Server>) -> Result<T, String>) -> Result<T, String> {
        let (id, name) = self.me.get_untracked();
        let result = with_engine(id, &name, async |engine: &mut Engine<Server>| action(engine).await).await;
        self.refresh().await;
        result.map_err(|e| if e == NO_KEY { "Enter your password in Messages first.".into() } else { e })
    }

    /// Catches up. Calls while one is running make it look once more.
    pub async fn refresh(self) {
        if self.refreshing.get_value() {
            self.again.set_value(true);
            return;
        }
        self.refreshing.set_value(true);
        loop {
            self.again.set_value(false);
            let (id, name) = self.me.get_untracked();
            match with_engine(id, &name, async |engine: &mut Engine<Server>| engine.sync().await).await {
                Ok(overview) => {
                    if self.overview.with_untracked(|o| *o != overview) {
                        self.overview.set(overview);
                    }
                    if self.status.get_untracked() != Status::Ready {
                        self.status.set(Status::Ready);
                    }
                    if let Some(chat) = self.open.get_untracked() {
                        self.load_newest(&chat).await;
                    }
                }
                Err(e) if e == NO_KEY || e == KEY_REPLACED => self.status.set(Status::Locked),
                // Once running, a hiccup doesn't take the window away.
                Err(e) if self.status.get_untracked() != Status::Ready => self.status.set(Status::Failed(e)),
                Err(e) => leptos::logging::warn!("Messages: couldn't catch up: {e}"),
            }
            if !self.again.get_value() {
                break;
            }
        }
        self.refreshing.set_value(false);
    }

    /// Opens the live connection, and again whenever it drops.
    fn connect(self) {
        let location = window().location();
        let (Ok(protocol), Ok(host)) = (location.protocol(), location.host()) else { return };
        let scheme = if protocol == "https:" { "wss" } else { "ws" };
        let Ok(socket) = web_sys::WebSocket::new(&format!("{scheme}://{host}/api/background/live")) else { return };
        let this = socket.clone();
        let current = move || SOCKET.with_borrow(|s| s.as_ref() == Some(&this));

        let opened = Closure::<dyn Fn()>::new(move || {
            self.live.set(true);
            self.retry_ms.set_value(2000);
            // Something may have come while there was no connection.
            spawn_local(self.refresh());
        });
        let news = Closure::<dyn Fn()>::new(move || spawn_local(self.refresh()));
        let closed = Closure::<dyn Fn()>::new(move || {
            if !current() {
                return; // Replaced by a newer one.
            }
            self.live.set(false);
            let wait = self.retry_ms.get_value();
            self.retry_ms.set_value((wait * 2).min(60_000));
            let this = current.clone();
            spawn_local(async move {
                sleep(wait + random_bytes::<1>()[0] as u32 * 4).await;
                if this() && self.status.get_untracked() == Status::Ready {
                    self.connect();
                }
            });
        });
        socket.set_onopen(Some(opened.into_js_value().unchecked_ref()));
        socket.set_onmessage(Some(news.into_js_value().unchecked_ref()));
        socket.set_onclose(Some(closed.into_js_value().unchecked_ref()));
        if let Some(old) = SOCKET.replace(Some(socket)) {
            let _ = old.close();
        }
    }

    // ---------------- One chat ----------------

    /// Shows a chat's newest lines. None closes the current one.
    pub fn show(self, chat: Option<String>) {
        if self.open.get_untracked() == chat {
            return;
        }
        self.open.set(chat.clone());
        self.items.set(BTreeMap::new());
        self.earlier.set(false);
        if let Some(chat) = chat {
            spawn_local(async move { self.load_newest(&chat).await });
        }
    }

    async fn fetch(self, chat: &str, before: Option<i64>) -> Option<Vec<Item>> {
        let key = local_key(self.me.get_untracked().0)?;
        let kept = match message_history(chat.into(), before, false).await {
            Ok(kept) => kept,
            Err(e) => {
                leptos::logging::warn!("Messages: couldn't load the history: {}", error_text(e));
                return None;
            }
        };
        // Another chat may have been opened meanwhile.
        (self.open.get_untracked().as_deref() == Some(chat)).then(|| {
            let unreadable = |k: &Kept| Item { seq: k.seq, at_ms: k.at_ms, user_id: 0, name: String::new(), body: Body::Lost, open: false, searchable: false };
            kept.iter().map(|k| open_line(&key, chat, k).unwrap_or_else(|| unreadable(k))).collect()
        })
    }

    async fn load_newest(self, chat: &str) {
        let Some(page) = self.fetch(chat, None).await else { return };
        let full = page.len() >= PAGE;
        let first = page.first().map(|i| i.seq);
        let new: BTreeMap<i64, Item> = page.into_iter().map(|i| (i.seq, i)).collect();
        // A line can still arrive between ones already shown, so the page is
        // merged in. If it doesn't reach what's shown, it takes its place.
        let joins = self.items.with_untracked(|have| !full || have.keys().next_back() >= first.as_ref());
        let had = self.items.with_untracked(|have| !have.is_empty());
        if !joins || !had {
            self.earlier.set(full);
            if self.items.with_untracked(|have| *have != new) {
                self.items.set(new);
            }
        } else if self.items.with_untracked(|have| new.iter().any(|(seq, item)| have.get(seq) != Some(item))) {
            self.items.update(|have| have.extend(new));
        }
        // In the same moment, so nothing is shown twice or not at all.
        if self.outgoing.with_untracked(|o| o.iter().any(|m| m.sent && m.chat == chat)) {
            self.outgoing.update(|o| o.retain(|m| !(m.sent && m.chat == chat)));
        }
    }

    pub async fn load_earlier(self) {
        let Some(chat) = self.open.get_untracked() else { return };
        let Some(first) = self.items.with_untracked(|i| i.keys().next().copied()) else { return };
        let Some(page) = self.fetch(&chat, Some(first)).await else { return };
        self.earlier.set(page.len() >= PAGE);
        self.items.update(|have| have.extend(page.into_iter().map(|i| (i.seq, i))));
    }

    /// The reader has seen the open chat to its end.
    pub fn seen(self) {
        let Some(id) = self.open.get_untracked() else { return };
        let Some(last) = self.items.with_untracked(|i| i.keys().next_back().copied()) else { return };
        let behind = self.chat(&id).is_some_and(|c| c.unread > 0 && c.read_seq < last);
        if !behind {
            return;
        }
        self.overview.update(|o| {
            for c in o.chats.iter_mut().filter(|c| c.id == id) {
                (c.unread, c.read_seq) = (0, last);
            }
        });
        spawn_local(async move {
            let _ = mark_read(id, last).await;
        });
    }

    // ---------------- Searching, for the assistant in the Chat app ----------------

    /// There's a chat whose members all agreed to that.
    pub fn searchable(&self) -> bool {
        self.status.get_untracked() == Status::Ready && self.overview.with_untracked(|o| o.chats.iter().any(|c| c.search_on))
    }

    /// Looks through those chats, here in the browser. None if it couldn't.
    pub async fn search(self, find: FindMessages) -> Option<Found> {
        // Someone may have changed their mind a moment ago.
        let (id, name) = self.me.get_untracked();
        let overview = with_engine(id, &name, async |e: &mut Engine<Server>| e.sync().await).await.ok()?;
        let key = local_key(id)?;
        let blocked: Vec<i64> = overview.blocked.iter().map(|b| b.user_id).collect();
        let mut sources = Vec::new();
        let mut room = MAX_SEARCHED;
        for chat in overview.chats.into_iter().filter(|c| c.search_on) {
            let mut items = Vec::new();
            let mut before = None;
            loop {
                let page = message_history(chat.id.clone(), before, true).await.ok()?;
                before = page.first().map(|k| k.seq);
                let full = page.len() >= SEARCH_PAGE;
                room = room.saturating_sub(page.len());
                items.splice(0..0, page.iter().filter_map(|k| open_line(&key, &chat.id, k)));
                let old = find.since_ms.is_some_and(|s| page.first().is_some_and(|k| k.at_ms < s));
                if !full || old || room == 0 {
                    break;
                }
            }
            sources.push(Source { id: chat.id, title: chat.title, items });
        }
        spawn_local(self.refresh());
        Some(recall::search(&sources, &find, &blocked))
    }

    // ---------------- Sending ----------------

    /// Sends a message. With `ask`, the assistant then answers it in the
    /// chat.
    pub fn send(self, chat: String, text: String, ask: bool) {
        let uid = b64(&random_bytes::<16>());
        self.outgoing.update(|o| o.push(Outgoing { uid, chat, text, ask, sent: false, failed: None }));
        spawn_local(self.deliver());
    }

    pub fn retry(self, uid: String) {
        self.outgoing.update(|o| o.iter_mut().filter(|m| m.uid == uid).for_each(|m| m.failed = None));
        spawn_local(self.deliver());
    }

    pub fn discard(self, uid: &str) {
        self.outgoing.update(|o| o.retain(|m| m.uid != uid));
    }

    /// Sends what's waiting, one after another so the order stays.
    async fn deliver(self) {
        if self.sending.get_value() {
            return;
        }
        self.sending.set_value(true);
        while let Some(m) = self.outgoing.with_untracked(|o| o.iter().find(|m| !m.sent && m.failed.is_none()).cloned()) {
            let (id, name) = self.me.get_untracked();
            let content = Content::Text(m.text.clone());
            let result = with_engine(id, &name, async |e: &mut Engine<Server>| e.send_as(&m.chat, &m.uid, content.clone()).await).await;
            let ok = result.is_ok();
            self.outgoing.update(|o| {
                for one in o.iter_mut().filter(|o| o.uid == m.uid) {
                    match &result {
                        Ok(()) => one.sent = true,
                        Err(e) if e == NO_KEY => one.failed = Some("Enter your password in Messages first.".into()),
                        Err(e) => one.failed = Some(e.clone()),
                    }
                }
            });
            if ok {
                let (chat, uid) = (m.chat.clone(), m.uid.clone());
                spawn_local(async move {
                    self.refresh().await;
                    if self.open.get_untracked().as_ref() != Some(&chat) {
                        self.discard(&uid);
                    }
                });
                if m.ask {
                    spawn_local(self.ask(m.chat, m.text));
                }
            }
        }
        self.sending.set_value(false);
    }

    /// Sends the part of the chat everyone opened to the assistant to this
    /// person's model, and posts the answer, encrypted, in the chat.
    async fn ask(self, chat: String, question: String) {
        self.asking.set(Some(chat.clone()));
        let blocked: Vec<i64> = self.overview.with_untracked(|o| o.blocked.iter().map(|b| b.user_id).collect());
        let result = async {
            if !self.chat(&chat).is_some_and(|c| c.assistant_on) {
                return Err("Not everyone in this chat agrees to the assistant any more.".to_string());
            }
            let mut items = self.fetch(&chat, None).await.ok_or("The chat couldn't be loaded.")?;
            // The question itself goes separately.
            if let Some(at) = items.iter().rposition(|i| matches!(&i.body, Body::Message(Content::Text(t)) if *t == question)) {
                items.remove(at);
            }
            let lines = items
                .into_iter()
                .filter(|i| i.open && !blocked.contains(&i.user_id))
                .filter_map(|i| match i.body {
                    Body::Message(Content::Text(text)) => Some(AskLine { name: i.name, text, assistant: false }),
                    Body::Message(Content::Assistant { text, .. }) => Some(AskLine { name: i.name, text, assistant: true }),
                    _ => None,
                })
                .collect();
            let Answer { text, model } = ask_about_chat(chat.clone(), lines, question).await.map_err(error_text)?;
            let content = Content::Assistant { text, model };
            self.act(async |e: &mut Engine<Server>| e.send(&chat, content.clone()).await).await
        }
        .await;
        self.asking.set(None);
        if let Err(why) = result {
            let uid = b64(&random_bytes::<16>());
            let text = "The assistant couldn't answer.".to_string();
            self.outgoing.update(|o| o.push(Outgoing { uid, chat, text, ask: false, sent: false, failed: Some(format!("\0{why}")) }));
        }
    }
}
