//! What a browser does with its messages: catch up with the relay, decrypt,
//! file each message in the person's sealed history, let their and other
//! people's new browsers into chats, and send.
//!
//! It reaches the server through [`Link`], so the tests run many people
//! against the real relay without a browser. `messenger.rs` is the browser's
//! side of it.
//!
//! **Order matters.** Decrypting uses up keys, so state is saved only after
//! the history is stored, and before anything is sent. If a step fails, the
//! caller throws the engine away and loads the last saved state.

use crate::e2ee::*;
use crate::messaging::*;
use crate::vault::{b64, random_bytes};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The relay, as this browser reaches it.
#[allow(async_fn_in_trait)]
pub trait Link {
    async fn add_device(&self, device: NewDevice) -> Result<(), String>;
    async fn add_packages(&self, device: &str, packages: Vec<Blob>, last_resort: Option<Blob>) -> Result<(), String>;
    async fn sync(&self, device: &str, seen: BTreeMap<String, i64>) -> Result<Synced, String>;
    async fn keep(&self, chat: &str, lines: Vec<KeepIn>) -> Result<(), String>;
    async fn claim(&self, people: Vec<i64>, devices: Vec<String>) -> Result<Vec<Claimed>, String>;
    async fn create(&self, chat: &str, kind: ChatKind, device: &str, commit: CommitIn, fresh: bool) -> Result<Created, String>;
    async fn commit(&self, chat: &str, device: &str, commit: CommitIn) -> Result<Posted, String>;
    async fn post(&self, chat: &str, device: &str, message: MessageIn) -> Result<Posted, String>;
    async fn rejoin(&self, chat: &str, device: &str) -> Result<(), String>;
    async fn save_directory(&self, version: i64, sealed: Blob) -> Result<bool, String>;
    /// Keeps this browser's state, sealed, for next time.
    async fn save(&self, sealed: Vec<u8>) -> Result<(), String>;
}

/// How often a change is tried again when others got there first.
const TRIES: usize = 8;

fn new_id() -> String {
    b64(&random_bytes::<16>())
}
fn state_place(user_id: i64) -> String {
    format!("device/{user_id}")
}
fn history_place(chat: &str) -> String {
    format!("history/{chat}")
}

/// Someone's identity key as first seen, and whether the reader compared
/// safety codes with them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub name: String,
    pub account: Vec<u8>,
    #[serde(default)]
    pub verified: bool,
    /// The key changed and the reader hasn't been told, or hasn't said OK.
    #[serde(default)]
    pub changed: bool,
}

/// The reader's address book, shared by their browsers and sealed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Directory {
    pub people: BTreeMap<i64, Contact>,
    /// Chat names, for browsers that aren't let in yet and after leaving.
    pub chats: BTreeMap<String, String>,
}

/// One line of history as sealed.
#[derive(Serialize, Deserialize)]
struct Line {
    user_id: i64,
    name: String,
    body: Body,
    #[serde(default)]
    open: bool,
    #[serde(default)]
    searchable: bool,
}

pub fn open_line(key: &AccountKey, chat: &str, kept: &Kept) -> Option<Item> {
    let line: Line = key.open(&history_place(chat), &kept.sealed.0)?;
    Some(Item { seq: kept.seq, at_ms: kept.at_ms, user_id: line.user_id, name: line.name, body: line.body, open: line.open, searchable: line.searchable })
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersonView {
    pub user_id: i64,
    pub name: String,
    pub admin: bool,
    pub agreed: bool,
    /// Agreed to searching from the Chat app.
    pub agreed_search: bool,
    /// None until this browser is in the chat with them.
    pub account: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// This browser is in the chat.
    In,
    /// Waiting for someone's browser to let this one in.
    Waiting,
    /// Left, removed, or replaced by a fresh chat.
    Ended,
}

/// A chat as listed and opened on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatView {
    pub id: String,
    pub kind: ChatKind,
    pub title: String,
    pub people: Vec<PersonView>,
    pub standing: Standing,
    pub admin: bool,
    pub assistant_on: bool,
    /// Everybody lets each other's assistant search this chat.
    pub search_on: bool,
    pub last: Option<Item>,
    pub last_seq: i64,
    pub read_seq: i64,
    pub unread: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overview {
    /// Newest activity first.
    pub chats: Vec<ChatView>,
    pub blocked: Vec<Someone>,
    pub directory: Directory,
}

#[derive(Default, Serialize, Deserialize)]
struct Progress {
    /// How far each chat has been read from the relay's log.
    seen: BTreeMap<String, i64>,
    /// The change of ours that each chat is waiting for, as sent, to know
    /// it again in the log.
    pending: BTreeMap<String, Vec<u8>>,
}

pub struct Engine<L> {
    link: L,
    key: AccountKey,
    device: Device,
    progress: Progress,
    directory: (i64, Directory),
    /// Chat names met while catching up, for the address book.
    titles: BTreeMap<String, String>,
    /// Browsers whose key packages didn't work; not tried again for now.
    bad: BTreeSet<String>,
}

impl<L: Link> Engine<L> {
    /// Signs this browser up as a new device.
    pub async fn enroll(link: L, key: AccountKey, user_id: i64, username: &str) -> Result<Self, String> {
        let device = Device::new(&key, user_id, username)?;
        let packages = device.key_packages(PACKAGES)?.into_iter().map(Blob).collect();
        let new = NewDevice { id: device.id.clone(), key_id: key.id(), packages, last_resort: Blob(device.last_resort_package()?) };
        let engine = Self { link, key, device, progress: Progress::default(), directory: Default::default(), titles: BTreeMap::new(), bad: BTreeSet::new() };
        engine.save().await?;
        engine.link.add_device(new).await?;
        Ok(engine)
    }

    /// Carries on from what [`Link::save`] was given. None if it can't be
    /// read, or was another account's.
    pub fn load(link: L, key: AccountKey, user_id: i64, sealed: &[u8]) -> Option<Self> {
        let (device, progress): (Blob, Progress) = key.open(&state_place(user_id), sealed)?;
        let device = Device::load(&device.0).filter(|d| d.user_id == user_id)?;
        Some(Self { link, key, device, progress, directory: Default::default(), titles: BTreeMap::new(), bad: BTreeSet::new() })
    }

    async fn save(&self) -> Result<(), String> {
        let state = (Blob(self.device.save()), &self.progress);
        self.link.save(self.key.seal(&state_place(self.device.user_id), &state)).await
    }

    pub fn device_id(&self) -> &str {
        &self.device.id
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    // ---------------- Catching up ----------------

    /// Fetches and files everything new, lets browsers in and out where
    /// needed, and says how things stand.
    pub async fn sync(&mut self) -> Result<Overview, String> {
        let mut tries = 0;
        loop {
            let synced = self.link.sync(&self.device.id, self.progress.seen.clone()).await?;
            self.read_directory(&synced);
            let mut again = self.take_in(&synced).await?;
            if !again && tries < TRIES {
                again = self.tidy(&synced).await?;
                tries += 1;
            }
            if again {
                continue;
            }
            self.top_up(&synced).await?;
            self.write_directory(&synced).await?;
            return Ok(self.overview(synced));
        }
    }

    /// Reads new log entries. Returns whether to ask again: there is more,
    /// or something here changed what the relay should send.
    async fn take_in(&mut self, synced: &Synced) -> Result<bool, String> {
        let mut again = false;
        let mut dirty = false;
        for chat in &synced.chats {
            let id = &chat.id;
            if let Some((seq, welcome)) = &chat.welcome
                && self.progress.seen.get(id).is_none_or(|seen| seen < seq || !self.device.has_chat(id))
            {
                self.device.forget_chat(id);
                self.progress.pending.remove(id);
                if let Err(e) = self.device.join(id, &welcome.0) {
                    log(&format!("couldn't join a chat: {e}"));
                    self.progress.seen.remove(id);
                    self.link.rejoin(id, &self.device.id).await?;
                    dirty = true;
                    continue;
                }
                self.note_title(id);
                // Another browser of the same person was here first: nothing
                // new to tell.
                let alone = self.device.chat(id).is_some_and(|c| c.people.get(&self.device.user_id).is_some_and(|p| p.devices.len() == 1));
                if alone {
                    let line = self.line(self.device.user_id, &self.device.username, Body::Notices(vec![Notice::YouJoined]), Agreed::default());
                    self.link.keep(id, vec![self.keep_in(id, *seq, line)]).await?;
                }
                self.progress.seen.insert(id.clone(), *seq);
                (dirty, again) = (true, true);
            }
            if !chat.entries.is_empty() && self.device.has_chat(id) {
                dirty = true;
                again |= self.read_entries(chat).await? || chat.more;
            } else if !chat.inside && self.device.has_chat(id) && chat.entries.is_empty() {
                // Out of it, and everything from before is read.
                self.device.forget_chat(id);
                self.progress.seen.remove(id);
                self.progress.pending.remove(id);
                dirty = true;
            } else if chat.inside && chat.welcome.is_none() && !self.device.has_chat(id) {
                // The relay thinks we're in, but the keys are gone.
                self.link.rejoin(id, &self.device.id).await?;
                self.progress.seen.remove(id);
                (dirty, again) = (true, true);
            }
        }
        // Chats that no longer exist.
        let known: BTreeSet<_> = synced.chats.iter().map(|c| &c.id).collect();
        let lost: Vec<String> =
            self.progress.seen.keys().chain(self.progress.pending.keys()).filter(|id| !known.contains(id)).cloned().collect();
        for id in lost {
            self.device.forget_chat(&id);
            self.progress.seen.remove(&id);
            self.progress.pending.remove(&id);
            dirty = true;
        }
        if dirty {
            self.save().await?;
        }
        Ok(again)
    }

    /// Goes through one chat's new entries in order. Returns whether to ask
    /// again.
    async fn read_entries(&mut self, chat: &ChatSync) -> Result<bool, String> {
        let id = &chat.id;
        let mut lines = Vec::new();
        let mut last = self.progress.seen.get(id).copied().unwrap_or(0);
        let mut broken = false;
        for entry in &chat.entries {
            if entry.seq <= last {
                continue;
            }
            let ours = entry.device == self.device.id;
            if entry.commit {
                let result = if ours {
                    match self.progress.pending.remove(id) {
                        Some(bytes) if bytes == entry.body.0 => self.device.apply_own(id, &entry.gone),
                        _ => Err(Refused::Broken("a change of ours isn't known here".into())),
                    }
                } else {
                    self.progress.pending.remove(id);
                    self.device.apply(id, &entry.body.0, &entry.gone)
                };
                match result {
                    Ok(applied) => {
                        if !applied.notices.is_empty() {
                            let who = chat.members.iter().find(|m| m.user_id == entry.user_id).map(|m| m.username.clone()).unwrap_or_default();
                            let line = self.line(entry.user_id, &who, Body::Notices(applied.notices), Agreed::default());
                            lines.push(self.keep_in(id, entry.seq, line));
                        }
                        last = entry.seq;
                        self.note_title(id);
                        if applied.removed_us {
                            break;
                        }
                    }
                    Err(Refused::Broken(why)) => {
                        log(&format!("a change to a chat was refused: {why}"));
                        broken = true;
                        break;
                    }
                }
            } else {
                last = entry.seq;
                if ours {
                    continue; // The copy was stored when it was sent.
                }
                let kept = match self.device.decrypt(id, &entry.body.0) {
                    // The relay's word for who sent it isn't trusted.
                    Ok((who, content, agreed)) => {
                        let line = self.line(who.user_id, &who.username, Body::Message(content), agreed);
                        KeepIn { message: who.user_id != self.device.user_id, ..self.keep_in(id, entry.seq, line) }
                    }
                    Err(e) => {
                        log(&format!("a message couldn't be read: {e}"));
                        let who = chat.members.iter().find(|m| m.user_id == entry.user_id).map(|m| m.username.clone()).unwrap_or_default();
                        KeepIn { lost: true, ..self.keep_in(id, entry.seq, self.line(entry.user_id, &who, Body::Lost, Agreed::default())) }
                    }
                };
                lines.push(kept);
            }
        }
        if !lines.is_empty() {
            self.link.keep(id, lines).await?;
        }
        if broken {
            self.device.forget_chat(id);
            self.progress.seen.remove(id);
            self.link.rejoin(id, &self.device.id).await?;
            return Ok(true);
        }
        self.progress.seen.insert(id.clone(), last);
        Ok(false)
    }

    fn note_title(&mut self, chat: &str) {
        let Some(state) = self.device.chat(chat) else { return };
        let title = match state.meta.kind {
            ChatKind::Group => Some(state.meta.name),
            ChatKind::Direct => state.people.into_values().find(|p| p.user_id != self.device.user_id).map(|p| p.username),
        };
        if let Some(title) = title {
            self.titles.insert(chat.into(), title);
        }
    }

    fn line(&self, user_id: i64, name: &str, body: Body, agreed: Agreed) -> Line {
        Line { user_id, name: name.into(), body, open: agreed.assistant, searchable: agreed.search }
    }

    fn keep_in(&self, chat: &str, seq: i64, line: Line) -> KeepIn {
        KeepIn { seq, message: false, lost: false, sealed: Blob(self.key.seal(&history_place(chat), &line)) }
    }

    /// Brings each encrypted group in line with who belongs in it: new
    /// browsers of its people in, gone ones out. Any member's browser may do
    /// it; whoever is first wins. Returns whether anything changed.
    async fn tidy(&mut self, synced: &Synced) -> Result<bool, String> {
        for chat in &synced.chats {
            if !chat.inside || chat.closed || chat.left {
                continue;
            }
            let Some(state) = self.device.chat(&chat.id) else { continue };
            let here = |device: &str| state.people.values().any(|p| p.devices.contains(device));
            // Only people already in the encrypted group: the relay can't
            // bring in anyone by itself.
            let wanted: Vec<String> = chat
                .devices
                .iter()
                .filter(|d| state.people.contains_key(&d.user_id) && !self.bad.contains(&d.id))
                .filter(|d| !here(&d.id) || chat.gone.contains(&d.id) && d.id != self.device.id)
                .map(|d| d.id.clone())
                .collect();
            let gone: Vec<&String> = chat.gone.iter().filter(|d| here(d) && **d != self.device.id).collect();
            if wanted.is_empty() && gone.is_empty() {
                continue;
            }
            let added = if wanted.is_empty() { Vec::new() } else { self.take_packages(vec![], wanted.clone()).await? };
            self.bad.extend(wanted.iter().filter(|w| !added.iter().any(|(id, _)| &id.device_id == *w)).cloned());
            // Someone who still belongs keeps their last place until a new
            // browser of theirs can take it.
            let member = |id: &i64| chat.members.iter().any(|m| m.user_id == *id);
            let removed: Vec<String> = gone
                .into_iter()
                .filter(|g| {
                    let Some(person) = state.people.values().find(|p| p.devices.contains(*g)) else { return false };
                    !member(&person.user_id)
                        || added.iter().any(|(id, _)| id.user_id == person.user_id)
                        || person.devices.iter().any(|d| !chat.gone.contains(d))
                })
                .cloned()
                .collect();
            if added.is_empty() && removed.is_empty() {
                continue;
            }
            // Someone else may have been first; either way, look again.
            let packages = added.into_iter().map(|(_, p)| p).collect();
            self.send_commit(&chat.id, packages, removed, None, vec![], vec![]).await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Takes and checks key packages. Ones that don't check out are left out.
    async fn take_packages(&self, people: Vec<i64>, devices: Vec<String>) -> Result<Vec<(Identity, openmls::prelude::KeyPackage)>, String> {
        let claimed = self.link.claim(people, devices).await?;
        Ok(claimed
            .into_iter()
            .filter_map(|c| match self.device.read_key_package(&c.package.0) {
                Ok((id, package)) if id.user_id == c.device.user_id && id.device_id == c.device.id => Some((id, package)),
                Ok(_) => None,
                Err(e) => {
                    log(&format!("a browser can't be let in: {e}"));
                    None
                }
            })
            .collect())
    }

    async fn top_up(&mut self, synced: &Synced) -> Result<(), String> {
        let missing = PACKAGES.saturating_sub(synced.packages.max(0) as usize);
        if missing <= PACKAGES / 4 && !synced.renew {
            return Ok(());
        }
        let packages = self.device.key_packages(missing)?.into_iter().map(Blob).collect();
        let last_resort = if synced.renew { Some(Blob(self.device.last_resort_package()?)) } else { None };
        self.save().await?;
        self.link.add_packages(&self.device.id, packages, last_resort).await
    }

    // ---------------- Sending and changing ----------------

    /// Makes one change. It takes effect here when it comes back in the log.
    async fn send_commit(
        &mut self,
        chat: &str,
        add: Vec<openmls::prelude::KeyPackage>,
        remove: Vec<String>,
        meta: Option<&Meta>,
        people_added: Vec<i64>,
        people_removed: Vec<i64>,
    ) -> Result<Posted, String> {
        let commit = self.prepare(chat, add, &remove, meta, people_added, people_removed)?;
        self.save().await?;
        self.link.commit(chat, &self.device.id, commit).await
    }

    fn prepare(
        &mut self,
        chat: &str,
        add: Vec<openmls::prelude::KeyPackage>,
        remove: &[String],
        meta: Option<&Meta>,
        people_added: Vec<i64>,
        people_removed: Vec<i64>,
    ) -> Result<CommitIn, String> {
        let c = self.device.commit(chat, add, remove, meta)?;
        // Without anyone removed by name, whoever goes was gone already.
        let gone = if people_removed.is_empty() { remove } else { &[] };
        if let Err(why) = self.device.check_own(chat, gone) {
            log(&format!("a change here isn't allowed: {why}"));
            return Err("Only an admin of the group can do that.".into());
        }
        self.progress.pending.insert(chat.into(), c.commit.clone());
        Ok(CommitIn {
            uid: new_id(),
            epoch: c.epoch,
            commit: Blob(c.commit),
            welcome: c.welcome.map(Blob),
            added: c.added,
            removed: c.removed,
            people_added,
            people_removed,
        })
    }

    /// Encrypts and sends. The caller shows it once it's in the history.
    pub async fn send(&mut self, chat: &str, content: Content) -> Result<(), String> {
        self.send_as(chat, &new_id(), content).await
    }

    /// The same with a chosen id: sending it again counts once.
    pub async fn send_as(&mut self, chat: &str, uid: &str, content: Content) -> Result<(), String> {
        for _ in 0..TRIES {
            if !self.device.has_chat(chat) {
                self.sync().await?; // Perhaps just let in.
            }
            let state = self.device.chat(chat).ok_or("This browser isn't in the chat yet.")?;
            let (epoch, body) = self.device.encrypt(chat, &content)?;
            // The key that sealed it is used up, even if sending fails.
            self.save().await?;
            let line = self.line(self.device.user_id, &self.device.username, Body::Message(content.clone()), state.agreed);
            let copy = Blob(self.key.seal(&history_place(chat), &line));
            match self.link.post(chat, &self.device.id, MessageIn { uid: uid.into(), epoch, body: Blob(body), copy }).await? {
                Posted::Done => return Ok(()),
                Posted::Stale => {
                    self.sync().await?;
                }
            }
        }
        Err("The chat is very busy. Try again in a moment.".into())
    }

    /// Starts a chat and returns its id; for two people who have one
    /// already, that one's, unless `fresh`.
    pub async fn start(&mut self, kind: ChatKind, name: &str, people: Vec<i64>, fresh: bool) -> Result<String, String> {
        if people.is_empty() && kind == ChatKind::Direct {
            return Err("Choose someone to write to.".into());
        }
        let name = check_name(kind, name)?;
        let me = self.device.user_id;
        let mut everyone = people.clone();
        everyone.push(me);
        let mut packages = self.take_packages(everyone, vec![]).await?;
        packages.retain(|(id, _)| id.device_id != self.device.id);
        if let Some(missing) = people.iter().find(|p| !packages.iter().any(|(id, _)| id.user_id == **p)) {
            let name = self.directory.1.people.get(missing).map(|c| c.name.clone()).unwrap_or("Someone you chose".into());
            return Err(format!("{name} can't be reached yet. They need to sign in to Terrarium first."));
        }
        let chat = new_id();
        self.device.create_chat(&chat, kind, &name)?;
        self.progress.seen.insert(chat.clone(), 0);
        let packages: Vec<_> = packages.into_iter().map(|(_, p)| p).collect();
        let commit = self.prepare(&chat, packages, &[], None, people, vec![])?;
        // Before the answer, in case it never comes.
        self.save().await?;
        if commit.welcome.is_none() {
            return Err("Choose at least one other person.".into());
        }
        let created = self.link.create(&chat, kind, &self.device.id, commit, fresh).await;
        let id = match created {
            Ok(Created::Done) => chat,
            Ok(Created::Exists(id)) => {
                let _ = self.drop_chat(&chat).await;
                id
            }
            Err(e) => {
                // If it did get through, the relay will say we're in it, and
                // this browser asks to be let in again.
                let _ = self.drop_chat(&chat).await;
                return Err(e);
            }
        };
        // It exists now, so trouble here mustn't look like it doesn't.
        let _ = self.sync().await;
        Ok(id)
    }

    async fn drop_chat(&mut self, chat: &str) -> Result<(), String> {
        self.device.forget_chat(chat);
        self.progress.seen.remove(chat);
        self.progress.pending.remove(chat);
        self.save().await
    }

    /// Changes a chat, trying again when someone else's change came first.
    /// `plan` says what to change given how the chat is now; None if it's
    /// already so.
    async fn alter(&mut self, chat: &str, plan: impl Fn(&ChatState) -> Result<Option<Change>, String>) -> Result<(), String> {
        for _ in 0..TRIES {
            self.sync().await?;
            let state = self.device.chat(chat).ok_or("This browser isn't in the chat yet.")?;
            let Some(change) = plan(&state)? else { return Ok(()) };
            let added = if change.add.is_empty() { Vec::new() } else { self.take_packages(change.add.clone(), vec![]).await? };
            if let Some(missing) = change.add.iter().find(|p| !added.iter().any(|(id, _)| id.user_id == **p)) {
                let name = self.directory.1.people.get(missing).map(|c| c.name.clone()).unwrap_or("That person".into());
                return Err(format!("{name} can't be reached yet. They need to sign in to Terrarium first."));
            }
            let remove = change.remove.iter().filter_map(|p| state.people.get(p)).flat_map(|p| p.devices.iter().cloned()).collect();
            let packages = added.into_iter().map(|(_, p)| p).collect();
            if self.send_commit(chat, packages, remove, change.meta.as_ref(), change.add, change.remove).await? == Posted::Done {
                self.sync().await?;
                return Ok(());
            }
        }
        Err("The chat is very busy. Try again in a moment.".into())
    }

    pub async fn add_people(&mut self, chat: &str, people: Vec<i64>) -> Result<(), String> {
        self.alter(chat, |s| {
            let add: Vec<i64> = people.iter().copied().filter(|p| !s.people.contains_key(p)).collect();
            if s.people.len() + add.len() > MAX_PEOPLE {
                return Err(format!("A group can have up to {MAX_PEOPLE} people."));
            }
            Ok((!add.is_empty()).then_some(Change { add, ..Default::default() }))
        })
        .await
    }

    pub async fn remove_person(&mut self, chat: &str, person: i64) -> Result<(), String> {
        self.alter(chat, |s| {
            if !s.people.contains_key(&person) {
                return Ok(None);
            }
            let mut meta = s.meta.clone();
            meta.admins.remove(&person);
            Ok(Some(Change { remove: vec![person], meta: Some(meta), ..Default::default() }))
        })
        .await
    }

    pub async fn rename(&mut self, chat: &str, name: &str) -> Result<(), String> {
        let name = check_name(ChatKind::Group, name)?;
        self.settings(chat, |m, _| m.name = name.clone()).await
    }

    pub async fn set_admin(&mut self, chat: &str, person: i64, admin: bool) -> Result<(), String> {
        self.settings(chat, |m, _| {
            if admin {
                m.admins.insert(person);
            } else {
                m.admins.remove(&person);
            }
        })
        .await
    }

    /// Agrees that the assistant may read the chat, or turns it off. Turning
    /// it off withdraws only one's own agreement, which is enough.
    pub async fn agree(&mut self, chat: &str, yes: bool) -> Result<(), String> {
        self.settings(chat, |m, me| {
            if yes {
                m.assistant.insert(me);
            } else {
                m.assistant.remove(&me);
            }
        })
        .await
    }

    /// The same for searching from the Chat app.
    pub async fn agree_search(&mut self, chat: &str, yes: bool) -> Result<(), String> {
        self.settings(chat, |m, me| {
            if yes {
                m.search.insert(me);
            } else {
                m.search.remove(&me);
            }
        })
        .await
    }

    async fn settings(&mut self, chat: &str, change: impl Fn(&mut Meta, i64)) -> Result<(), String> {
        let me = self.device.user_id;
        self.alter(chat, |s| {
            let mut meta = s.meta.clone();
            change(&mut meta, me);
            Ok((meta != s.meta).then_some(Change { meta: Some(meta), ..Default::default() }))
        })
        .await
    }

    // ---------------- The address book ----------------

    fn read_directory(&mut self, synced: &Synced) {
        self.directory = match &synced.directory {
            Some((version, sealed)) => (*version, self.key.open("directory", &sealed.0).unwrap_or_default()),
            None => Default::default(),
        };
    }

    /// Notes everyone's identity key when first met, and when it changes.
    async fn write_directory(&mut self, synced: &Synced) -> Result<(), String> {
        let mut new = self.directory.1.clone();
        new.chats.append(&mut self.titles);
        for chat in &synced.chats {
            let Some(state) = self.device.chat(&chat.id) else { continue };
            for p in state.people.values().filter(|p| p.user_id != self.device.user_id) {
                // During a change, old and new browsers can be there at once;
                // `Person` holds the first one's key, so wait until it settles.
                let entry = new.people.entry(p.user_id).or_insert_with(|| Contact {
                    name: p.username.clone(),
                    account: p.account.clone(),
                    verified: false,
                    changed: false,
                });
                if entry.account != p.account {
                    *entry = Contact { name: p.username.clone(), account: p.account.clone(), verified: false, changed: true };
                }
            }
        }
        if new != self.directory.1 {
            self.put_directory(new).await?;
        }
        Ok(())
    }

    async fn put_directory(&mut self, new: Directory) -> Result<(), String> {
        let version = self.directory.0 + 1;
        if self.link.save_directory(version, Blob(self.key.seal("directory", &new))).await? {
            self.directory = (version, new);
        }
        Ok(())
    }

    /// Records that the reader compared safety codes, or has seen that
    /// someone's changed.
    pub async fn trust(&mut self, person: i64, verified: bool) -> Result<(), String> {
        for _ in 0..TRIES {
            self.sync().await?;
            let mut new = self.directory.1.clone();
            let Some(contact) = new.people.get_mut(&person) else { return Ok(()) };
            (contact.verified, contact.changed) = (verified, false);
            let wanted = new.clone();
            self.put_directory(new).await?;
            if self.directory.1 == wanted {
                return Ok(());
            }
        }
        Err("That couldn't be saved. Try again.".into())
    }

    // ---------------- For the screen ----------------

    fn overview(&self, synced: Synced) -> Overview {
        let mut chats: Vec<ChatView> = synced.chats.into_iter().map(|c| self.view(c)).collect();
        chats.sort_by_key(|c| std::cmp::Reverse(c.last.as_ref().map_or(0, |l| l.at_ms)));
        Overview { chats, blocked: synced.blocked, directory: self.directory.1.clone() }
    }

    fn view(&self, chat: ChatSync) -> ChatView {
        let me = self.device.user_id;
        let state = self.device.chat(&chat.id);
        let people: Vec<PersonView> = match &state {
            // The encrypted group is the truth.
            Some(s) => s
                .people
                .values()
                .map(|p| PersonView {
                    user_id: p.user_id,
                    name: p.username.clone(),
                    admin: s.admins.contains(&p.user_id),
                    agreed: s.meta.assistant.contains(&p.user_id),
                    agreed_search: s.meta.search.contains(&p.user_id),
                    account: Some(p.account.clone()),
                })
                .collect(),
            None => chat
                .members
                .iter()
                .map(|m| PersonView { user_id: m.user_id, name: m.username.clone(), admin: false, agreed: false, agreed_search: false, account: None })
                .collect(),
        };
        let title = match chat.kind {
            ChatKind::Direct => people.iter().find(|p| p.user_id != me).map(|p| p.name.clone()),
            ChatKind::Group => state.as_ref().map(|s| s.meta.name.clone()),
        };
        // Someone who left, or a name this browser can't see now.
        let title = title.or_else(|| self.directory.1.chats.get(&chat.id).cloned()).unwrap_or_else(|| match chat.kind {
            ChatKind::Direct => "Chat".into(),
            ChatKind::Group => "Group".into(),
        });
        let standing = if chat.left || chat.closed {
            Standing::Ended
        } else if state.is_some() {
            Standing::In
        } else {
            Standing::Waiting
        };
        ChatView {
            last: chat.last.as_ref().and_then(|k| open_line(&self.key, &chat.id, k)),
            admin: state.as_ref().is_some_and(|s| s.admins.contains(&me)) && chat.kind == ChatKind::Group,
            assistant_on: state.as_ref().is_some_and(|s| s.agreed.assistant),
            search_on: !chat.left && !chat.closed && state.as_ref().is_some_and(|s| s.agreed.search),
            id: chat.id,
            kind: chat.kind,
            title,
            people,
            standing,
            last_seq: chat.last_seq,
            read_seq: chat.read_seq,
            unread: chat.unread,
        }
    }
}

#[derive(Default)]
struct Change {
    add: Vec<i64>,
    remove: Vec<i64>,
    meta: Option<Meta>,
}

fn check_name(kind: ChatKind, name: &str) -> Result<String, String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    match kind {
        ChatKind::Direct => Ok(String::new()),
        ChatKind::Group if name.is_empty() => Err("Give the group a name.".into()),
        ChatKind::Group if name.chars().count() > MAX_NAME_CHARS => Err(format!("Use at most {MAX_NAME_CHARS} characters for the name.")),
        ChatKind::Group => Ok(name),
    }
}

fn log(text: &str) {
    #[cfg(target_arch = "wasm32")]
    leptos::logging::warn!("Messages: {text}");
    #[cfg(not(target_arch = "wasm32"))]
    let _ = text;
}

#[cfg(all(test, feature = "ssr"))]
mod tests {
    use super::*;
    use crate::db::Db;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// The real relay on a database in memory, with a bad connection.
    #[derive(Clone)]
    struct Wire {
        db: Db,
        user: i64,
        saved: Rc<RefCell<Vec<u8>>>,
        /// One call in this many fails, half of them after it took effect.
        trouble: Rc<Cell<u64>>,
        dice: Rc<Cell<u64>>,
    }

    fn roll(dice: &Cell<u64>, below: u64) -> u64 {
        let mut x = dice.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        dice.set(x);
        (x >> 11) % below
    }

    impl Wire {
        fn trouble(&self) -> bool {
            self.trouble.get() > 0 && roll(&self.dice, 2 * self.trouble.get()) == 0
        }
        async fn call<T>(&self, f: impl Future<Output = Result<T, String>>) -> Result<T, String> {
            if self.trouble() {
                return Err("offline".into());
            }
            let result = f.await;
            if self.trouble() { Err("offline".into()) } else { result }
        }
    }
    fn flat<T>(r: Result<Result<(T, Vec<i64>), String>, String>) -> Result<T, String> {
        r?.map(|(t, _)| t)
    }

    impl Link for Wire {
        async fn add_device(&self, d: NewDevice) -> Result<(), String> {
            self.call(async { self.db.add_message_device(self.user, d, "Test".into()).await.map(|_| ()) }).await
        }
        async fn add_packages(&self, device: &str, p: Vec<Blob>, l: Option<Blob>) -> Result<(), String> {
            self.call(self.db.add_key_packages(self.user, device.into(), p, l)).await
        }
        async fn sync(&self, device: &str, seen: BTreeMap<String, i64>) -> Result<Synced, String> {
            self.call(self.db.sync_messages(self.user, device.into(), seen)).await
        }
        async fn keep(&self, chat: &str, lines: Vec<KeepIn>) -> Result<(), String> {
            self.call(async { self.db.keep_messages(self.user, chat.into(), lines).await.map(|_| ()) }).await
        }
        async fn claim(&self, people: Vec<i64>, devices: Vec<String>) -> Result<Vec<Claimed>, String> {
            self.call(self.db.claim_packages(self.user, people, devices)).await
        }
        async fn create(&self, chat: &str, kind: ChatKind, device: &str, c: CommitIn, fresh: bool) -> Result<Created, String> {
            self.call(async { flat(self.db.create_chat(self.user, chat.into(), kind, device.into(), c, fresh).await) }).await
        }
        async fn commit(&self, chat: &str, device: &str, c: CommitIn) -> Result<Posted, String> {
            self.call(async { flat(self.db.commit_change(self.user, chat.into(), device.into(), c).await) }).await
        }
        async fn post(&self, chat: &str, device: &str, m: MessageIn) -> Result<Posted, String> {
            self.call(async { flat(self.db.post_message(self.user, chat.into(), device.into(), m).await) }).await
        }
        async fn rejoin(&self, chat: &str, device: &str) -> Result<(), String> {
            self.call(async { self.db.rejoin_chat(self.user, chat.into(), device.into()).await.map(|_| ()) }).await
        }
        async fn save_directory(&self, version: i64, sealed: Blob) -> Result<bool, String> {
            self.call(self.db.save_directory(self.user, version, sealed)).await
        }
        async fn save(&self, sealed: Vec<u8>) -> Result<(), String> {
            *self.saved.borrow_mut() = sealed;
            Ok(())
        }
    }

    /// One browser. Like the real one, it starts every action from what it
    /// last saved.
    struct Browser {
        wire: Wire,
        key: AccountKey,
        name: String,
    }

    impl Browser {
        async fn open(&self) -> Engine<Wire> {
            Engine::load(self.wire.clone(), self.key.clone(), self.wire.user, &self.wire.saved.borrow()).expect("the saved state opens")
        }
        async fn sync(&self) -> Result<Overview, String> {
            self.open().await.sync().await
        }
        async fn say(&self, chat: &str, text: &str) -> Result<(), String> {
            self.open().await.send(chat, Content::Text(text.into())).await
        }
        async fn view(&self, chat: &str) -> ChatView {
            self.sync().await.unwrap().chats.into_iter().find(|c| c.id == chat).expect("the chat is listed")
        }
        async fn history(&self, chat: &str) -> Vec<Item> {
            let kept = self.wire.db.message_history(self.wire.user, chat.into(), None, 500).await.unwrap();
            kept.iter().map(|k| open_line(&self.key, chat, k).expect("the history opens")).collect()
        }
        async fn texts(&self, chat: &str) -> Vec<String> {
            self.history(chat)
                .await
                .into_iter()
                .filter_map(|i| match i.body {
                    Body::Message(Content::Text(t)) => Some(format!("{}: {t}", i.name)),
                    _ => None,
                })
                .collect()
        }
        /// Another browser of the same person.
        async fn another(&self) -> Browser {
            let wire = Wire { saved: Rc::default(), ..self.wire.clone() };
            Engine::enroll(wire.clone(), self.key.clone(), wire.user, &self.name).await.unwrap();
            Browser { wire, key: self.key.clone(), name: self.name.clone() }
        }
    }

    async fn person(db: &Db, id: i64, name: &str) -> Browser {
        let row = name.to_string();
        db.run(move |c| {
            c.execute(
                "INSERT INTO users (id, username, password_file, dk_password, dk_recovery, created_ms) VALUES (?, ?, x'', x'', x'', 0)",
                rusqlite::params![id, row],
            )
        })
        .await
        .unwrap();
        let key = AccountKey::random();
        let wrapped = WrappedKey { id: key.id(), wrapped: Blob(key.wrap(&password_key(b"x"))) };
        db.set_message_key(id, wrapped, None).await.unwrap();
        let wire = Wire { db: db.clone(), user: id, saved: Rc::default(), trouble: Rc::default(), dice: Rc::new(Cell::new(0x9E37_79B9_7F4A_7C15)) };
        Engine::enroll(wire.clone(), key.clone(), id, name).await.unwrap();
        Browser { wire, key, name: name.into() }
    }

    async fn log_size(db: &Db) -> i64 {
        db.run(|c| c.query_row("SELECT count(*) FROM msg_log", [], |r| r.get(0))).await.unwrap()
    }

    #[actix_web::test]
    async fn two_people_write_to_each_other() {
        let db = Db::in_memory();
        let (ana, ben) = (person(&db, 1, "ana").await, person(&db, 2, "ben").await);
        let chat = ana.open().await.start(ChatKind::Direct, "", vec![2], false).await.unwrap();
        ana.say(&chat, "hello").await.unwrap();
        ana.say(&chat, "are you there?").await.unwrap();
        // Ben was away for all of it.
        let view = ben.view(&chat).await;
        assert_eq!((view.title.as_str(), view.unread, view.standing), ("ana", 2, Standing::In));
        ben.say(&chat, "yes!").await.unwrap();
        ana.sync().await.unwrap();
        for b in [&ana, &ben] {
            assert_eq!(b.texts(&chat).await, ["ana: hello", "ana: are you there?", "ben: yes!"]);
        }
        assert_eq!(ben.view(&chat).await.unread, 0);
        // The relay keeps nothing once everybody has it.
        (ana.sync().await.unwrap(), ben.sync().await.unwrap(), ana.sync().await.unwrap());
        assert_eq!(log_size(&db).await, 0);
        // Starting it again gives the same chat, from either side.
        assert_eq!(ben.open().await.start(ChatKind::Direct, "", vec![1], false).await.unwrap(), chat);

        // Blocked: nothing gets through, either way.
        db.block_person(2, 1, true).await.unwrap();
        assert!(ana.say(&chat, "hey").await.is_err());
        assert!(ben.say(&chat, "hey").await.is_err());
        db.block_person(2, 1, false).await.unwrap();
        ana.say(&chat, "back").await.unwrap();
    }

    #[actix_web::test]
    async fn a_second_browser_is_let_in_and_sees_the_history() {
        let db = Db::in_memory();
        let (ana, ben) = (person(&db, 1, "ana").await, person(&db, 2, "ben").await);
        let chat = ana.open().await.start(ChatKind::Direct, "", vec![2], false).await.unwrap();
        ana.say(&chat, "one").await.unwrap();
        ben.sync().await.unwrap();

        let phone = ben.another().await;
        let view = phone.view(&chat).await;
        assert_eq!((view.standing, view.title.as_str()), (Standing::Waiting, "ana"));
        assert_eq!(phone.texts(&chat).await, ["ana: one"]);
        assert!(phone.say(&chat, "too soon").await.is_err());
        // Anyone in the chat opens the door.
        ana.sync().await.unwrap();
        assert_eq!(phone.view(&chat).await.standing, Standing::In);
        phone.say(&chat, "from my phone").await.unwrap();
        ana.say(&chat, "nice").await.unwrap();
        for b in [&ana, &ben, &phone] {
            b.sync().await.unwrap();
            assert_eq!(b.texts(&chat).await, ["ana: one", "ben: from my phone", "ana: nice"]);
        }
        // Nobody is told about it: it's the same person.
        assert_eq!(ana.history(&chat).await.iter().filter(|i| matches!(i.body, Body::Notices(_))).count(), 1);

        // Signed out of Messages: the phone gets nothing more.
        let id = phone.open().await.device_id().to_string();
        db.remove_message_device(2, id.clone()).await.unwrap();
        ana.sync().await.unwrap();
        assert!(!ana.open().await.device().chat(&chat).unwrap().people[&2].devices.contains(&id));
        assert_eq!(phone.sync().await.unwrap_err(), UNKNOWN_DEVICE);
        ana.say(&chat, "bye phone").await.unwrap();
        assert_eq!(ben.view(&chat).await.unread, 1);
    }

    #[actix_web::test]
    async fn groups() {
        let db = Db::in_memory();
        let mut all = Vec::new();
        for (id, name) in [(1, "ana"), (2, "ben"), (3, "cat"), (4, "dan")] {
            all.push(person(&db, id, name).await);
        }
        let [ana, ben, cat, dan] = &all[..] else { unreachable!() };
        assert!(ana.open().await.start(ChatKind::Group, "  ", vec![2], false).await.is_err());
        let chat = ana.open().await.start(ChatKind::Group, " Book  club ", vec![2, 3], false).await.unwrap();
        let view = ben.view(&chat).await;
        assert_eq!((view.title.as_str(), view.people.len(), view.admin), ("Book club", 3, false));
        // Only an admin may. It isn't even sent, as the others would refuse it.
        assert!(ben.open().await.add_people(&chat, vec![4]).await.is_err());
        assert!(ben.open().await.remove_person(&chat, 3).await.is_err());
        assert!(ben.open().await.rename(&chat, "Mine").await.is_err());
        ben.say(&chat, "worth a try").await.unwrap();
        ana.open().await.add_people(&chat, vec![4]).await.unwrap();
        ana.open().await.rename(&chat, "Films").await.unwrap();
        ana.open().await.set_admin(&chat, 2, true).await.unwrap();
        assert!(ben.view(&chat).await.admin);
        cat.say(&chat, "hi").await.unwrap();
        // Dan is away, gets a last message, and is removed.
        ben.open().await.remove_person(&chat, 4).await.unwrap();
        ana.say(&chat, "dan is gone").await.unwrap();
        let view = dan.view(&chat).await;
        assert_eq!((view.standing, view.title.as_str()), (Standing::Ended, "Films"));
        assert_eq!(dan.texts(&chat).await, ["cat: hi"]);
        assert!(dan.say(&chat, "hello?").await.is_err());
        // Back again, without what was said in between.
        ben.open().await.add_people(&chat, vec![4]).await.unwrap();
        dan.sync().await.unwrap();
        ana.say(&chat, "welcome back").await.unwrap();
        dan.sync().await.unwrap();
        assert_eq!(dan.texts(&chat).await, ["cat: hi", "ana: welcome back"]);

        // Ana leaves; nothing more reaches her, and the rest carry on.
        db.leave_chat(1, chat.clone(), false).await.unwrap();
        cat.say(&chat, "ana left").await.unwrap();
        assert_eq!(ana.view(&chat).await.standing, Standing::Ended);
        assert!(!ana.texts(&chat).await.contains(&"cat: ana left".to_string()));
        ben.sync().await.unwrap();
        let state = ben.open().await.device().chat(&chat).unwrap();
        assert_eq!(state.people.keys().copied().collect::<Vec<_>>(), [2, 3, 4]);
        let told = ben.history(&chat).await.into_iter().any(|i| i.body == Body::Notices(vec![Notice::Left { name: "ana".into() }]));
        assert!(told);
        db.leave_chat(1, chat.clone(), true).await.unwrap();
        assert!(ana.sync().await.unwrap().chats.is_empty() && ana.history(&chat).await.is_empty());
    }

    #[actix_web::test]
    async fn the_assistant_is_agreed_on_by_everyone() {
        let db = Db::in_memory();
        let (ana, ben, cat) = (person(&db, 1, "ana").await, person(&db, 2, "ben").await, person(&db, 3, "cat").await);
        let chat = ana.open().await.start(ChatKind::Group, "Trip", vec![2], false).await.unwrap();
        ana.say(&chat, "before").await.unwrap();
        ana.open().await.agree(&chat, true).await.unwrap();
        assert!(!ana.view(&chat).await.assistant_on);
        ben.open().await.agree(&chat, true).await.unwrap();
        assert!(ana.view(&chat).await.assistant_on);
        ben.say(&chat, "during").await.unwrap();
        ana.say(&chat, "mine").await.unwrap();
        ana.open().await.add_people(&chat, vec![3]).await.unwrap();
        ana.say(&chat, "after").await.unwrap();
        for b in [&ana, &ben] {
            assert!(!b.view(&chat).await.assistant_on);
            // Only what was said while everybody agreed may be read.
            let open: Vec<_> = b.history(&chat).await.into_iter().filter(|i| i.open).map(|i| i.body).collect();
            assert_eq!(open, [Body::Message(Content::Text("during".into())), Body::Message(Content::Text("mine".into()))]);
        }
        cat.open().await.agree(&chat, true).await.unwrap();
        assert!(ben.view(&chat).await.assistant_on);

        // Searching is agreed on apart from that.
        for b in [&ana, &ben, &cat] {
            assert!(!b.view(&chat).await.search_on);
            b.open().await.agree_search(&chat, true).await.unwrap();
        }
        ben.say(&chat, "find this").await.unwrap();
        ana.sync().await.unwrap();
        let found: Vec<_> = ana.history(&chat).await.into_iter().filter(|i| i.searchable).map(|i| i.body).collect();
        assert_eq!(found, [Body::Message(Content::Text("find this".into()))]);
        db.leave_chat(1, chat.clone(), false).await.unwrap();
        assert!(!ana.view(&chat).await.search_on);
    }

    #[actix_web::test]
    async fn starting_over_and_lost_browsers() {
        let db = Db::in_memory();
        let (ana, ben) = (person(&db, 1, "ana").await, person(&db, 2, "ben").await);
        let chat = ana.open().await.start(ChatKind::Direct, "", vec![2], false).await.unwrap();
        // Being let in and writing is one step.
        ben.say(&chat, "hi").await.unwrap();
        ana.sync().await.unwrap();
        ana.open().await.trust(2, true).await.unwrap();
        assert!(ana.sync().await.unwrap().directory.people[&2].verified);
        let left = ana.open().await.start(ChatKind::Group, "Old", vec![2], false).await.unwrap();
        ben.sync().await.unwrap();
        db.leave_chat(2, left.clone(), false).await.unwrap();
        ana.sync().await.unwrap();
        assert!(ben.sync().await.unwrap().chats.iter().any(|c| c.id == left));

        // Ben used his recovery key: a new messages key, nothing old opens.
        let key = AccountKey::random();
        let wrapped = WrappedKey { id: key.id(), wrapped: Blob(vec![1; 40]) };
        assert!(db.set_message_key(2, wrapped.clone(), None).await.is_err());
        db.set_message_key(2, wrapped, Some(ben.key.id())).await.unwrap();
        let wire = Wire { saved: Rc::default(), ..ben.wire.clone() };
        assert!(Engine::load(wire.clone(), key.clone(), 2, &ben.wire.saved.borrow()).is_none());
        Engine::enroll(wire.clone(), key.clone(), 2, "ben").await.unwrap();
        let ben = Browser { wire, key, name: "ben".into() };
        assert_eq!(ben.view(&chat).await.standing, Standing::Waiting);
        assert!(ben.sync().await.unwrap().chats.iter().all(|c| c.id != left));

        // Ana's browser lets the new one in, and says the key is new.
        let seen = ana.sync().await.unwrap().directory.people[&2].clone();
        assert!(seen.changed && !seen.verified);
        assert!(ana.history(&chat).await.iter().any(|i| i.body == Body::Notices(vec![Notice::KeyChanged { name: "ben".into() }])));
        ana.say(&chat, "is that you?").await.unwrap();
        ben.sync().await.unwrap();
        assert_eq!(ben.texts(&chat).await, ["ana: is that you?"]);

        // Both lose their browsers' data: nobody is left to let anyone in.
        let (ana, ben) = (ana.another().await, ben.another().await);
        for old in [1, 2] {
            for d in db.message_devices(old).await.unwrap() {
                let new = [ana.open().await.device_id().to_string(), ben.open().await.device_id().to_string()];
                if !new.contains(&d.id) {
                    db.remove_message_device(old, d.id).await.unwrap();
                }
            }
        }
        (ana.sync().await.unwrap(), ben.sync().await.unwrap(), ana.sync().await.unwrap());
        assert_eq!(ana.view(&chat).await.standing, Standing::Waiting);
        let fresh = ana.open().await.start(ChatKind::Direct, "", vec![2], true).await.unwrap();
        assert_ne!(fresh, chat);
        ana.say(&fresh, "again").await.unwrap();
        ben.sync().await.unwrap();
        assert_eq!(ben.texts(&fresh).await, ["ana: again"]);
        assert_eq!(ben.view(&chat).await.standing, Standing::Ended);
        assert_eq!(ana.texts(&chat).await, ["ben: hi", "ana: is that you?"]);
    }

    /// Five people with seven browsers do things at random over a bad
    /// connection. Afterwards everybody must agree on everything.
    async fn mayhem(seed: u64) {
        let db = Db::in_memory();
        let mut all = Vec::new();
        for (id, name) in [(1, "ana"), (2, "ben"), (3, "cat"), (4, "dan"), (5, "eve")] {
            all.push(person(&db, id, name).await);
        }
        for i in [0, 1] {
            let more = all[i].another().await;
            all.push(more);
        }
        let dice = Rc::new(Cell::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
        let chat = all[0].open().await.start(ChatKind::Group, "Chaos", vec![2, 3], false).await.unwrap();
        for b in &mut all {
            b.sync().await.unwrap();
            b.wire.dice = dice.clone();
            b.wire.trouble = Rc::new(Cell::new(12));
        }
        let mut sent = Vec::new();
        for step in 0..90 {
            let b = &all[roll(&dice, all.len() as u64) as usize];
            let someone = 1 + roll(&dice, 5) as i64;
            match roll(&dice, 20) {
                0..=8 => {
                    let text = format!("{seed}/{step}");
                    if b.say(&chat, &text).await.is_ok() {
                        sent.push(format!("{}: {text}", b.name));
                    }
                }
                9..=13 => drop(b.sync().await),
                14 => drop(b.open().await.agree(&chat, roll(&dice, 2) == 0).await),
                15 if b.wire.user <= 1 => drop(b.open().await.add_people(&chat, vec![someone]).await),
                16 if b.wire.user <= 1 && someone > 1 => drop(b.open().await.remove_person(&chat, someone).await),
                17 if b.wire.user == 1 => drop(b.open().await.rename(&chat, &format!("Chaos {step}")).await),
                18 if b.wire.user > 2 => drop(db.leave_chat(b.wire.user, chat.clone(), false).await),
                _ => {}
            }
        }
        for b in &all {
            b.wire.trouble.set(0);
        }
        for _ in 0..4 {
            for b in &all {
                b.sync().await.unwrap();
            }
        }
        // Everybody in the chat is in step and hears everybody.
        let inside: Vec<_> = {
            let mut v = Vec::new();
            for b in &all {
                let view = b.sync().await.unwrap().chats.into_iter().find(|c| c.id == chat);
                match view.map(|v| v.standing) {
                    Some(Standing::In) => v.push(b),
                    Some(Standing::Waiting) => panic!("seed {seed}: {} is stuck outside", b.name),
                    _ => {}
                }
            }
            v
        };
        assert!(inside.len() >= 2, "seed {seed}");
        let states: Vec<_> = futures::future::join_all(inside.iter().map(|b| async { b.open().await.device().chat(&chat).unwrap() })).await;
        assert!(states.windows(2).all(|w| w[0].epoch == w[1].epoch && w[0].people == w[1].people && w[0].meta == w[1].meta), "seed {seed}");
        for b in &inside {
            b.say(&chat, "still here").await.unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        }
        for b in &inside {
            b.sync().await.unwrap();
            let texts = b.texts(&chat).await;
            assert_eq!(texts.iter().filter(|t| t.ends_with("still here")).count(), inside.len(), "seed {seed}: {}", b.name);
        }
        // Ana, who never left, has every message that was sent, once, in
        // the order of the log. A failed one may have got through too.
        let ana = all[0].texts(&chat).await;
        let mut rest = ana.iter();
        for s in &sent {
            assert!(rest.any(|t| t == s), "seed {seed}: ana misses {s} or has it out of order");
        }
        assert_eq!(ana.iter().filter(|t| !t.ends_with("still here")).collect::<BTreeSet<_>>().len(), ana.len() - inside.len(), "seed {seed}");
        assert!(!all[0].history(&chat).await.iter().any(|i| i.body == Body::Lost), "seed {seed}: ana couldn't read something");
    }

    /// One seed each, so they run side by side. MAYHEM=n moves on to other
    /// seeds.
    macro_rules! mayhem {
        ($($name:ident $n:literal)*) => {$(
            #[actix_web::test]
            async fn $name() {
                let round: u64 = std::env::var("MAYHEM").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
                mayhem(round * 100 + $n).await;
            }
        )*};
    }
    mayhem! { mayhem_1 1 mayhem_2 2 mayhem_3 3 mayhem_4 4 mayhem_5 5 mayhem_6 6 mayhem_7 7 mayhem_8 8 }

    #[actix_web::test]
    async fn saved_state_stays_small() {
        let db = Db::in_memory();
        let (ana, ben) = (person(&db, 1, "ana").await, person(&db, 2, "ben").await);
        let empty = ana.wire.saved.borrow().len();
        let chat = ana.open().await.start(ChatKind::Direct, "", vec![2], false).await.unwrap();
        for i in 0..60 {
            ana.say(&chat, &format!("message {i}")).await.unwrap();
            ben.sync().await.unwrap();
        }
        for i in 0..10 {
            ana.open().await.agree(&chat, i % 2 == 0).await.unwrap();
        }
        let full = ana.wire.saved.borrow().len();
        println!("empty: {empty}, after: {full}");
        assert!(full < empty + 200_000, "{empty} → {full}");
    }
}
