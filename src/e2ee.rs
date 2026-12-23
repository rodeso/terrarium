//! End-to-end encryption for Messages, using MLS (RFC 9420) from openmls.
//!
//! This module is the cryptography only: no network, storage or screen, so
//! the tests can run many devices side by side. `messenger.rs` drives it.
//!
//! **Keys.** Each account has a *messages key*, made in the browser. The
//! server stores it only wrapped by a key derived from the password, which
//! the server never sees. From it come:
//! - the account's identity key, which signs that account's devices, so the
//!   server can't slip in a device of its own;
//! - the keys that seal message history, contacts and this device's state.
//!
//! **Devices.** Each browser is a device with its own MLS keys, and a chat
//! is an MLS group of devices.
//!
//! **Rules.** Who may add, remove or rename is checked by every member's
//! device, against settings kept inside the encrypted group ([`Meta`]). That
//! includes who has agreed to let the assistant read the chat, so the server
//! can't fake it.

use crate::vault::{Key, b64, random_bytes};
use ed25519_dalek::SigningKey;
use openmls::prelude::tls_codec::{Deserialize as _, Serialize as _};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::OpenMlsProvider;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_CHACHA20POLY1305_SHA256_Ed25519;
/// Where a chat's settings live in the MLS group (a private-use number).
const META_EXTENSION: u16 = 0xF7A1;
/// Messages are padded to a multiple of this, to blur their length.
const PADDING: usize = 128;
/// Longest message accepted, in characters.
pub const MAX_MESSAGE_CHARS: usize = 4000;
pub const MAX_NAME_CHARS: usize = 60;

// ======================================================================
// Account keys
// ======================================================================

fn derive(secret: &[u8], label: &str) -> Key {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<Sha512>::new(None, secret).expand(label.as_bytes(), &mut out).expect("32 bytes is a valid HKDF length");
    Key::from_slice(&out).expect("32 bytes")
}

/// The key that wraps the messages key, from OPAQUE's export key. Never
/// sent anywhere.
pub fn password_key(export_key: &[u8]) -> Key {
    derive(export_key, "terrarium v1 messages")
}

/// An account's messages key.
#[derive(Clone, Debug)]
pub struct AccountKey(Key);

impl AccountKey {
    pub fn random() -> Self {
        Self(Key::random())
    }
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        Key::from_slice(bytes).map(Self)
    }
    pub fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }

    /// Names the key without revealing it.
    pub fn id(&self) -> String {
        b64(&derive(self.bytes(), "terrarium v1 messages/id").bytes()[..16])
    }

    pub fn wrap(&self, password_key: &Key) -> Vec<u8> {
        password_key.wrap("terrarium/messages-key", &self.0)
    }
    pub fn unwrap(password_key: &Key, wrapped: &[u8]) -> Option<Self> {
        password_key.unwrap_key("terrarium/messages-key", wrapped).ok().map(Self)
    }

    fn identity(&self) -> SigningKey {
        SigningKey::from_bytes(derive(self.bytes(), "terrarium v1 messages/identity").bytes())
    }
    /// The public half of the account's identity key.
    pub fn identity_public(&self) -> Vec<u8> {
        self.identity().verifying_key().to_bytes().to_vec()
    }

    /// Seals something only this account's browsers may read. `place` says
    /// what it is, so the server can't swap one thing for another.
    pub fn seal<T: Serialize>(&self, place: &str, value: &T) -> Vec<u8> {
        derive(self.bytes(), "terrarium v1 messages/storage").seal_json(place, value)
    }
    pub fn open<T: serde::de::DeserializeOwned>(&self, place: &str, sealed: &[u8]) -> Option<T> {
        derive(self.bytes(), "terrarium v1 messages/storage").open_json(place, sealed).ok()
    }
    pub fn seal_bytes(&self, place: &str, value: &[u8]) -> Vec<u8> {
        derive(self.bytes(), "terrarium v1 messages/storage").seal(place, value)
    }
    pub fn open_bytes(&self, place: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        derive(self.bytes(), "terrarium v1 messages/storage").open(place, sealed).ok()
    }
}

/// The digits two people compare to be sure nobody sits between them. Both
/// see the same ones.
pub fn safety_code(a: (i64, &[u8]), b: (i64, &[u8])) -> String {
    let (first, second) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    let mut hash = Sha512::new();
    hash.update(b"terrarium v1 safety code");
    for (id, key) in [first, second] {
        hash.update(id.to_be_bytes());
        hash.update((key.len() as u32).to_be_bytes());
        hash.update(key);
    }
    let digest = hash.finalize();
    let group = |c: &[u8]| c.iter().fold(0u64, |n, &b| n << 8 | b as u64) % 100_000;
    digest.chunks_exact(5).take(12).map(|c| format!("{:05}", group(c))).collect::<Vec<_>>().join(" ")
}

// ======================================================================
// Who a device belongs to
// ======================================================================

/// What a device's MLS credential says: whose it is, signed by the
/// account's identity key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub user_id: i64,
    pub username: String,
    pub device_id: String,
    /// The account's public identity key.
    pub account: Vec<u8>,
    /// Signed by `account`: all of the above and the device's own key.
    signature: Vec<u8>,
}

impl Identity {
    fn signed_text(user_id: i64, username: &str, device_id: &str, device_key: &[u8]) -> Vec<u8> {
        serde_json::to_vec(&("terrarium v1 device", user_id, username, device_id, device_key)).expect("plain data")
    }

    fn new(account: &AccountKey, user_id: i64, username: &str, device_id: &str, device_key: &[u8]) -> Self {
        use ed25519_dalek::Signer;
        let key = account.identity();
        let signature = key.sign(&Self::signed_text(user_id, username, device_id, device_key)).to_bytes().to_vec();
        Self { user_id, username: username.into(), device_id: device_id.into(), account: account.identity_public(), signature }
    }

    /// Reads a credential and checks the account really signed this device.
    fn verified(credential: &Credential, device_key: &[u8]) -> Result<Self, String> {
        let bad = || "a device's identity isn't valid".to_string();
        let basic = BasicCredential::try_from(credential.clone()).map_err(|_| bad())?;
        let id: Self = serde_json::from_slice(basic.identity()).map_err(|_| bad())?;
        let key: [u8; 32] = id.account.as_slice().try_into().map_err(|_| bad())?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| bad())?;
        let signature = ed25519_dalek::Signature::from_slice(&id.signature).map_err(|_| bad())?;
        key.verify_strict(&Self::signed_text(id.user_id, &id.username, &id.device_id, device_key), &signature).map_err(|_| bad())?;
        Ok(id)
    }
}

// ======================================================================
// What a chat holds
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    /// Two people.
    Direct,
    Group,
}

/// A chat's settings, kept inside the encrypted group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub kind: ChatKind,
    /// Empty for two people.
    pub name: String,
    pub admins: BTreeSet<i64>,
    /// Who has agreed to let the assistant read this chat. It may only when
    /// everybody has.
    pub assistant: BTreeSet<i64>,
    /// Who has agreed to let each member's own assistant, in the Chat app,
    /// search this chat. A separate question: the others don't see it happen.
    #[serde(default)]
    pub search: BTreeSet<i64>,
}

/// What gets encrypted and sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    Text(String),
    /// The assistant's answer, posted by whoever asked.
    Assistant { text: String, model: String },
}

impl Content {
    fn is_acceptable(&self) -> bool {
        match self {
            Content::Text(t) => !t.trim().is_empty() && t.chars().count() <= MAX_MESSAGE_CHARS,
            // Answers are cut before sending, never this long.
            Content::Assistant { text, model } => text.chars().count() <= 4 * MAX_MESSAGE_CHARS && model.chars().count() <= 200,
        }
    }
}

/// Something that changed in a chat, shown as a line between messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notice {
    /// This device (and with it, usually, this person) joined.
    YouJoined,
    Added { name: String },
    Removed { name: String },
    Left { name: String },
    Renamed { name: String },
    Admin { name: String, now: bool },
    /// Someone agreed (or stopped agreeing) to the assistant. `on`: it may
    /// read the chat from here.
    Assistant { agreed: bool, on: bool },
    /// Everybody's agreement no longer covers the chat (someone joined).
    AssistantOff,
    /// It came on because the ones who hadn't agreed are gone.
    AssistantOn,
    /// The same three for searching from the Chat app.
    Search { agreed: bool, on: bool },
    SearchOff,
    SearchOn,
    /// A person's identity key is new: their safety code changed.
    KeyChanged { name: String },
}

/// One entry of a chat as shown and as kept in the history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub seq: i64,
    pub at_ms: i64,
    pub user_id: i64,
    pub name: String,
    pub body: Body,
    /// Everybody had agreed to the assistant when this was sent, so it may
    /// be shown to the model.
    #[serde(default)]
    pub open: bool,
    /// The same for searching from the Chat app.
    #[serde(default)]
    pub searchable: bool,
}

/// What everybody in a chat has agreed to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Agreed {
    pub assistant: bool,
    pub search: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Body {
    Message(Content),
    Notices(Vec<Notice>),
    /// Arrived, but couldn't be decrypted.
    Lost,
}

/// A person in a chat, with their devices there.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub user_id: i64,
    pub username: String,
    pub account: Vec<u8>,
    pub devices: BTreeSet<String>,
}

// ======================================================================
// A device
// ======================================================================

/// This browser as a device: its keys and the MLS state of every chat.
pub struct Device {
    pub user_id: i64,
    pub username: String,
    pub id: String,
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    credential: CredentialWithKey,
}

#[derive(Deserialize)]
struct SavedDevice {
    user_id: i64,
    username: String,
    id: String,
    signer: SignatureKeyPair,
    identity: Vec<u8>,
}

/// A commit ready to send, already waiting in the group's state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewCommit {
    pub epoch: u64,
    pub commit: Vec<u8>,
    pub welcome: Option<Vec<u8>>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// What a commit from someone else, or our own once accepted, changed.
#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    pub notices: Vec<Notice>,
    /// This device was removed; the chat is over for it.
    pub removed_us: bool,
}

/// Why something from the log couldn't be used.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The change breaks the chat's rules or can't be read. The chat can't
    /// go on, as others may have applied it.
    Broken(String),
}

fn broken(e: impl std::fmt::Display) -> Refused {
    Refused::Broken(e.to_string())
}

fn capabilities() -> Capabilities {
    Capabilities::new(
        None,
        Some(&[SUITE]),
        Some(&[ExtensionType::Unknown(META_EXTENSION), ExtensionType::LastResort]),
        None,
        Some(&[CredentialType::Basic]),
    )
}

fn join_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
        .padding_size(PADDING)
        .use_ratchet_tree_extension(true)
        // The server refuses messages for older epochs, so old keys can go.
        .max_past_epochs(0)
        .build()
}

fn meta_extensions(meta: &Meta) -> Result<Extensions<GroupContext>, String> {
    let required =
        RequiredCapabilitiesExtension::new(&[ExtensionType::Unknown(META_EXTENSION)], &[], &[CredentialType::Basic]);
    let bytes = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
    Extensions::from_vec(vec![Extension::RequiredCapabilities(required), Extension::Unknown(META_EXTENSION, UnknownExtension(bytes))])
        .map_err(|e| e.to_string())
}

fn read_meta(extensions: &Extensions<GroupContext>) -> Result<Meta, String> {
    let bytes = &extensions.unknown(META_EXTENSION).ok_or("the chat has no settings")?.0;
    let meta: Meta = serde_json::from_slice(bytes).map_err(|_| "the chat's settings can't be read")?;
    if meta.name.chars().count() > MAX_NAME_CHARS || meta.name.chars().any(char::is_control) {
        return Err("the chat's name isn't valid".into());
    }
    Ok(meta)
}

/// Everyone in a group, checked, with each device's place in it.
struct Roll {
    people: BTreeMap<i64, Person>,
    leaves: HashMap<String, LeafNodeIndex>,
    by_leaf: HashMap<LeafNodeIndex, Identity>,
}

impl Roll {
    fn of(members: impl Iterator<Item = Member>) -> Result<Self, String> {
        let mut roll = Self { people: BTreeMap::new(), leaves: HashMap::new(), by_leaf: HashMap::new() };
        for m in members {
            let id = Identity::verified(&m.credential, &m.signature_key)?;
            if roll.leaves.insert(id.device_id.clone(), m.index).is_some() {
                return Err("a device is in the chat twice".into());
            }
            let person = roll.people.entry(id.user_id).or_insert_with(|| Person {
                user_id: id.user_id,
                username: id.username.clone(),
                account: id.account.clone(),
                devices: BTreeSet::new(),
            });
            person.devices.insert(id.device_id.clone());
            roll.by_leaf.insert(m.index, id);
        }
        Ok(roll)
    }

    /// Admins still here. If none are left, everyone is one, so the chat
    /// isn't stuck.
    fn is_admin(&self, meta: &Meta, user_id: i64) -> bool {
        let mut here = meta.admins.iter().filter(|id| self.people.contains_key(id)).peekable();
        if here.peek().is_none() { self.people.contains_key(&user_id) } else { meta.admins.contains(&user_id) }
    }

    fn agreed(&self, meta: &Meta) -> Agreed {
        let everyone = |ids: &BTreeSet<i64>| self.people.len() > 1 && self.people.keys().all(|id| ids.contains(id));
        Agreed { assistant: everyone(&meta.assistant), search: everyone(&meta.search) }
    }
}

/// A chat's current state, for the screen and for deciding what to do.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatState {
    pub epoch: u64,
    pub meta: Meta,
    pub people: BTreeMap<i64, Person>,
    pub agreed: Agreed,
    pub admins: BTreeSet<i64>,
    pub waiting_commit: bool,
}

impl Device {
    pub fn new(account: &AccountKey, user_id: i64, username: &str) -> Result<Self, String> {
        let id = b64(&random_bytes::<16>());
        let signer = SignatureKeyPair::new(SUITE.signature_algorithm()).map_err(|_| "couldn't make this device's keys")?;
        let identity = Identity::new(account, user_id, username, &id, signer.public());
        let identity = serde_json::to_vec(&identity).map_err(|e| e.to_string())?;
        Ok(Self::assemble(user_id, username.into(), id, signer, identity, OpenMlsRustCrypto::default()))
    }

    fn assemble(user_id: i64, username: String, id: String, signer: SignatureKeyPair, identity: Vec<u8>, provider: OpenMlsRustCrypto) -> Self {
        let credential = CredentialWithKey { credential: BasicCredential::new(identity).into(), signature_key: signer.public().into() };
        Self { user_id, username, id, provider, signer, credential }
    }

    // ---------------- Saving ----------------

    /// Everything needed to carry on later. Holds secret keys: seal it.
    pub fn save(&self) -> Vec<u8> {
        let identity = BasicCredential::try_from(self.credential.credential.clone()).map(|c| c.identity().to_vec()).unwrap_or_default();
        // The same fields as `SavedDevice`.
        let head = serde_json::json!({
            "user_id": self.user_id, "username": self.username, "id": self.id, "signer": self.signer, "identity": identity,
        });
        let mut out = Vec::new();
        put(&mut out, &serde_json::to_vec(&head).expect("plain data"));
        for (k, v) in self.provider.storage().values.read().expect("one thread").iter() {
            put(&mut out, k);
            put(&mut out, v);
        }
        out
    }

    pub fn load(bytes: &[u8]) -> Option<Self> {
        let mut rest = bytes;
        let head: SavedDevice = serde_json::from_slice(take(&mut rest)?).ok()?;
        let provider = OpenMlsRustCrypto::default();
        {
            let mut values = provider.storage().values.write().expect("one thread");
            while !rest.is_empty() {
                let (k, v) = (take(&mut rest)?, take(&mut rest)?);
                values.insert(k.to_vec(), v.to_vec());
            }
        }
        Some(Self::assemble(head.user_id, head.username, head.id, head.signer, head.identity, provider))
    }

    // ---------------- Key packages ----------------

    /// Makes `count` one-time key packages, which let others add this device
    /// to a chat while it's away.
    pub fn key_packages(&self, count: usize) -> Result<Vec<Vec<u8>>, String> {
        (0..count).map(|_| self.key_package(false)).collect()
    }

    /// One that may be used again, for when the others have run out.
    pub fn last_resort_package(&self) -> Result<Vec<u8>, String> {
        self.key_package(true)
    }

    fn key_package(&self, last_resort: bool) -> Result<Vec<u8>, String> {
        let mut builder = KeyPackage::builder().leaf_node_capabilities(capabilities());
        if last_resort {
            builder = builder.mark_as_last_resort();
        }
        let bundle = builder.build(SUITE, &self.provider, &self.signer, self.credential.clone()).map_err(|e| e.to_string())?;
        bundle.key_package().tls_serialize_detached().map_err(|e| e.to_string())
    }

    /// Reads someone's key package. Returns whose device it is.
    pub fn read_key_package(&self, bytes: &[u8]) -> Result<(Identity, KeyPackage), String> {
        let package = KeyPackageIn::tls_deserialize_exact(bytes)
            .map_err(|e| e.to_string())?
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|e| e.to_string())?;
        if package.ciphersuite() != SUITE {
            return Err("a device uses other encryption".into());
        }
        if !package.life_time().has_acceptable_range() || package.life_time().validate().is_err() {
            return Err("a device's keys have expired".into());
        }
        let leaf = package.leaf_node();
        let id = Identity::verified(leaf.credential(), leaf.signature_key().as_slice())?;
        Ok((id, package))
    }

    // ---------------- Chats ----------------

    fn group(&self, chat: &str) -> Option<MlsGroup> {
        MlsGroup::load(self.provider.storage(), &GroupId::from_slice(chat.as_bytes())).ok().flatten()
    }

    pub fn has_chat(&self, chat: &str) -> bool {
        self.group(chat).is_some()
    }

    /// Starts a chat with only this device in it.
    pub fn create_chat(&self, chat: &str, kind: ChatKind, name: &str) -> Result<(), String> {
        let meta = Meta { kind, name: name.into(), admins: BTreeSet::from([self.user_id]), assistant: BTreeSet::new(), search: BTreeSet::new() };
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .padding_size(PADDING)
            .use_ratchet_tree_extension(true)
            .max_past_epochs(0)
            .capabilities(capabilities())
            .with_group_context_extensions(meta_extensions(&meta)?)
            .build();
        MlsGroup::new_with_group_id(&self.provider, &self.signer, &config, GroupId::from_slice(chat.as_bytes()), self.credential.clone())
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn forget_chat(&self, chat: &str) {
        if let Some(mut group) = self.group(chat) {
            let _ = group.delete(self.provider.storage());
        }
    }

    pub fn chat(&self, chat: &str) -> Option<ChatState> {
        let group = self.group(chat)?;
        let roll = Roll::of(group.members()).ok()?;
        let meta = read_meta(group.extensions()).ok()?;
        Some(ChatState {
            epoch: group.epoch().as_u64(),
            agreed: roll.agreed(&meta),
            admins: roll.people.keys().copied().filter(|&id| roll.is_admin(&meta, id)).collect(),
            people: roll.people,
            meta,
            waiting_commit: group.pending_commit().is_some(),
        })
    }

    /// Joins a chat this device was added to.
    pub fn join(&self, chat: &str, welcome: &[u8]) -> Result<(), String> {
        let MlsMessageBodyIn::Welcome(welcome) = MlsMessageIn::tls_deserialize_exact(welcome).map_err(|e| e.to_string())?.extract() else {
            return Err("the invitation isn't valid".into());
        };
        let staged = StagedWelcome::new_from_welcome(&self.provider, &join_config(), welcome, None).map_err(|e| e.to_string())?;
        if staged.group_context().group_id().as_slice() != chat.as_bytes() {
            return Err("the invitation is for another chat".into());
        }
        let roll = Roll::of(staged.members())?;
        let meta = read_meta(staged.group_context().extensions())?;
        if !roll.people.contains_key(&self.user_id) || meta.kind == ChatKind::Direct && roll.people.len() > 2 {
            return Err("the invitation isn't valid".into());
        }
        // Only we can agree to the assistant for ourselves, and unless one of
        // our own devices brought us in, we haven't.
        let sender = roll.by_leaf.get(&staged.welcome_sender_index()).ok_or("the invitation isn't valid")?;
        let ours = &roll.people[&self.user_id];
        if ours.devices.len() == 1 && sender.user_id != self.user_id && (meta.assistant.contains(&self.user_id) || meta.search.contains(&self.user_id)) {
            return Err("the invitation claims an agreement you never gave".into());
        }
        staged.into_group(&self.provider).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Encrypts a message for everyone in the chat. Returns the epoch it
    /// belongs to; the server refuses it if the chat has moved on.
    pub fn encrypt(&self, chat: &str, content: &Content) -> Result<(u64, Vec<u8>), String> {
        let mut group = self.group(chat).ok_or("this device isn't in the chat")?;
        let text = serde_json::to_vec(content).map_err(|e| e.to_string())?;
        let message = group.create_message(&self.provider, &self.signer, &text).map_err(|e| e.to_string())?;
        Ok((group.epoch().as_u64(), message.tls_serialize_detached().map_err(|e| e.to_string())?))
    }

    /// Decrypts a message. Returns who sent it, and what everybody
    /// had agreed to.
    pub fn decrypt(&self, chat: &str, bytes: &[u8]) -> Result<(Identity, Content, Agreed), String> {
        let mut group = self.group(chat).ok_or("this device isn't in the chat")?;
        let message = parse(bytes)?;
        let processed = group.process_message(&self.provider, message).map_err(|e| e.to_string())?;
        let Sender::Member(leaf) = processed.sender() else { return Err("the sender isn't in the chat".into()) };
        let roll = Roll::of(group.members())?;
        let sender = roll.by_leaf.get(leaf).cloned().ok_or("the sender isn't in the chat")?;
        let ProcessedMessageContent::ApplicationMessage(text) = processed.into_content() else {
            return Err("that isn't a message".into());
        };
        let content: Content = serde_json::from_slice(&text.into_bytes()).map_err(|_| "the message can't be read")?;
        if !content.is_acceptable() {
            return Err("the message can't be read".into());
        }
        Ok((sender, content, roll.agreed(&read_meta(group.extensions())?)))
    }

    /// Prepares one change to a chat: devices to add and remove, and new
    /// settings. It takes effect with [`Device::apply_own`], once the server
    /// has accepted it.
    pub fn commit(&self, chat: &str, add: Vec<KeyPackage>, remove: &[String], meta: Option<&Meta>) -> Result<NewCommit, String> {
        let group = self.group(chat).ok_or("this device isn't in the chat")?;
        let roll = Roll::of(group.members())?;
        // Rights don't outlive the devices they were given to: see `judge`.
        let old = read_meta(group.extensions())?;
        let mut new = meta.unwrap_or(&old).clone();
        new.admins.retain(|id| roll.people.contains_key(id));
        for agreed in [&mut new.assistant, &mut new.search] {
            agreed.retain(|id| roll.people.get(id).is_some_and(|p| p.devices.iter().any(|d| !remove.contains(d))));
        }
        self.commit_exactly(chat, add, remove, (new != old).then_some(&new))
    }

    fn commit_exactly(&self, chat: &str, add: Vec<KeyPackage>, remove: &[String], meta: Option<&Meta>) -> Result<NewCommit, String> {
        let mut group = self.group(chat).ok_or("this device isn't in the chat")?;
        group.clear_pending_commit(self.provider.storage()).map_err(|e| e.to_string())?;
        let roll = Roll::of(group.members())?;
        let mut added = Vec::new();
        for package in &add {
            let leaf = package.leaf_node();
            added.push(Identity::verified(leaf.credential(), leaf.signature_key().as_slice())?.device_id);
        }
        let leaves: Vec<_> = remove.iter().filter_map(|d| roll.leaves.get(d).copied()).collect();
        let epoch = group.epoch().as_u64();
        let mut builder = group.commit_builder().force_self_update(true).propose_removals(leaves).propose_adds(add);
        if let Some(meta) = meta {
            builder = builder.propose_group_context_extensions(meta_extensions(meta)?).map_err(|e| e.to_string())?;
        }
        let bundle = builder
            .load_psks(self.provider.storage())
            .map_err(|e| e.to_string())?
            .use_ratchet_tree_extension(true)
            .build(self.provider.rand(), self.provider.crypto(), &self.signer, |_| true)
            .map_err(|e| e.to_string())?
            .stage_commit(&self.provider)
            .map_err(|e| e.to_string())?;
        let welcome = bundle.to_welcome_msg().map(|w| w.tls_serialize_detached()).transpose().map_err(|e| e.to_string())?;
        let commit = bundle.commit().tls_serialize_detached().map_err(|e| e.to_string())?;
        Ok(NewCommit { epoch, commit, welcome, added, removed: remove.to_vec() })
    }

    /// Checks our own waiting commit as the others will, and drops it if they
    /// would refuse it.
    pub fn check_own(&self, chat: &str, gone: &[String]) -> Result<(), String> {
        let mut group = self.group(chat).ok_or("this device isn't in the chat")?;
        let staged = group.pending_commit().ok_or("there's no change to check")?;
        let Err(why) = judge(&group, group.own_leaf_index(), staged, gone) else { return Ok(()) };
        group.clear_pending_commit(self.provider.storage()).map_err(|e| e.to_string())?;
        Err(why)
    }

    /// Our own commit was accepted: move on to it.
    pub fn apply_own(&self, chat: &str, gone: &[String]) -> Result<Applied, Refused> {
        let mut group = self.group(chat).ok_or_else(|| broken("this device isn't in the chat"))?;
        let staged = group.pending_commit().ok_or_else(|| broken("a change of ours is missing here"))?;
        let applied = judge(&group, group.own_leaf_index(), staged, gone).map_err(broken)?;
        group.merge_pending_commit(&self.provider).map_err(broken)?;
        Ok(applied)
    }

    /// Someone else's commit: check it against the chat's rules, then apply
    /// it. `gone`: devices the server says no longer belong to the chat.
    pub fn apply(&self, chat: &str, bytes: &[u8], gone: &[String]) -> Result<Applied, Refused> {
        let mut group = self.group(chat).ok_or_else(|| broken("this device isn't in the chat"))?;
        // Theirs came first, so ours can't be used any more.
        group.clear_pending_commit(self.provider.storage()).map_err(broken)?;
        let message = parse(bytes).map_err(broken)?;
        // Expired keys were checked by whoever added them; checking again
        // later could split the chat.
        let processed = group
            .process_message_with_lifetime_policy(&self.provider, message, LeafNodeLifetimePolicy::Skip)
            .map_err(broken)?;
        let Sender::Member(leaf) = *processed.sender() else { return Err(broken("a change came from outside the chat")) };
        let ProcessedMessageContent::StagedCommitMessage(staged) = processed.into_content() else {
            return Err(broken("a change can't be read"));
        };
        let applied = judge(&group, leaf, &staged, gone).map_err(broken)?;
        group.merge_staged_commit(&self.provider, *staged).map_err(broken)?;
        if applied.removed_us {
            let _ = group.delete(self.provider.storage());
        }
        Ok(applied)
    }
}

fn parse(bytes: &[u8]) -> Result<ProtocolMessage, String> {
    MlsMessageIn::tls_deserialize_exact(bytes).map_err(|e| e.to_string())?.try_into_protocol_message().map_err(|e| e.to_string())
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn take<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, tail) = rest.split_at_checked(4)?;
    let (value, tail) = tail.split_at_checked(u32::from_be_bytes(len.try_into().ok()?) as usize)?;
    *rest = tail;
    Some(value)
}

/// Checks a commit against the chat's rules and says what it changes.
fn judge(group: &MlsGroup, committer: LeafNodeIndex, staged: &StagedCommit, gone: &[String]) -> Result<Applied, String> {
    let roll = Roll::of(group.members())?;
    let old = read_meta(group.extensions())?;
    let who = roll.by_leaf.get(&committer).ok_or("a change came from outside the chat")?;
    let admin = roll.is_admin(&old, who.user_id);
    let was = roll.agreed(&old);
    let mut applied = Applied::default();

    // Changing the device's own entry must not change whose it is.
    if let Some(leaf) = staged.update_path_leaf_node()
        && Identity::verified(leaf.credential(), leaf.signature_key().as_slice())? != *who
    {
        return Err("a device tried to become another".into());
    }

    let mut after: BTreeMap<i64, BTreeSet<String>> = roll.people.iter().map(|(id, p)| (*id, p.devices.clone())).collect();
    let mut added = Vec::new();
    for queued in staged.queued_proposals() {
        if *queued.sender() != Sender::Member(committer) {
            return Err("a change was made in someone else's name".into());
        }
        match queued.proposal() {
            Proposal::Add(add) => {
                let leaf = add.key_package().leaf_node();
                added.push(Identity::verified(leaf.credential(), leaf.signature_key().as_slice())?);
            }
            Proposal::Remove(remove) => {
                let target = roll.by_leaf.get(&remove.removed()).ok_or("a device that isn't here was removed")?;
                let allowed = target.user_id == who.user_id || admin && old.kind == ChatKind::Group || gone.contains(&target.device_id);
                if !allowed {
                    return Err(format!("{} removed someone without being an admin", who.username));
                }
                applied.removed_us |= remove.removed() == group.own_leaf_index();
                if let Some(devices) = after.get_mut(&target.user_id) {
                    devices.remove(&target.device_id);
                }
            }
            Proposal::GroupContextExtensions(_) => {}
            _ => return Err("a change of an unknown kind was made".into()),
        }
    }

    // Devices, then people, who arrive.
    let mut newcomers = BTreeSet::new();
    for id in &added {
        match roll.people.get(&id.user_id) {
            Some(person) => {
                if person.account != id.account && !applied.notices.iter().any(|n| matches!(n, Notice::KeyChanged { name } if *name == id.username)) {
                    applied.notices.push(Notice::KeyChanged { name: id.username.clone() });
                }
            }
            None => {
                let room = old.kind == ChatKind::Group && admin
                    || old.kind == ChatKind::Direct && roll.people.len() + newcomers.len() < 2
                    || newcomers.contains(&id.user_id);
                if !room {
                    return Err(format!("{} added someone without being allowed to", who.username));
                }
                if newcomers.insert(id.user_id) {
                    applied.notices.push(Notice::Added { name: id.username.clone() });
                }
            }
        }
        if !after.entry(id.user_id).or_default().insert(id.device_id.clone()) {
            return Err("a device was added twice".into());
        }
    }
    for (id, devices) in &after {
        if devices.is_empty() {
            let name = roll.people[id].username.clone();
            // The server lists the devices of people who left as gone.
            let left = *id == who.user_id || roll.people[id].devices.iter().all(|d| gone.contains(d));
            applied.notices.push(if left { Notice::Left { name } } else { Notice::Removed { name } });
        }
    }
    after.retain(|_, devices| !devices.is_empty());

    // Settings.
    let new = read_meta(staged.group_context().extensions())?;
    if new.kind != old.kind {
        return Err("a chat can't change its kind".into());
    }
    if new.name != old.name {
        if !admin || old.kind == ChatKind::Direct {
            return Err(format!("{} renamed the chat without being an admin", who.username));
        }
        applied.notices.push(Notice::Renamed { name: new.name.clone() });
    }
    for id in new.admins.symmetric_difference(&old.admins) {
        let now = new.admins.contains(id);
        let stale = !now && !roll.people.contains_key(id);
        let present = roll.people.get(id).filter(|_| after.contains_key(id));
        if !stale && !(admin && old.kind == ChatKind::Group && (!now || present.is_some())) {
            return Err(format!("{} changed the admins without being one", who.username));
        }
        if let Some(p) = present {
            applied.notices.push(Notice::Admin { name: p.username.clone(), now });
        }
    }
    // Anyone may withdraw anyone's agreement, but give only their own.
    if new.assistant.difference(&old.assistant).chain(new.search.difference(&old.search)).any(|id| *id != who.user_id) {
        return Err(format!("{} agreed to the assistant for someone else", who.username));
    }
    // Nobody arrives as an admin or having agreed already. Someone whose
    // devices were all replaced has to agree again too.
    let fresh = |id: &i64| after.get(id).is_some_and(|now| roll.people.get(id).is_none_or(|p| p.devices.is_disjoint(now)));
    if newcomers.iter().any(|id| new.admins.contains(id)) || new.assistant.iter().chain(&new.search).any(fresh) {
        return Err(format!("{} added someone with rights they can't have yet", who.username));
    }
    let mut tell = |new: &BTreeSet<i64>, old: &BTreeSet<i64>, was_on: bool, own: fn(bool, bool) -> Notice, off: Notice, came_on: Notice| {
        let on = after.len() > 1 && after.keys().all(|id| new.contains(id));
        let agreed = new.contains(&who.user_id);
        if agreed != old.contains(&who.user_id) {
            applied.notices.push(own(agreed, on));
        } else if was_on != on {
            applied.notices.push(if on { came_on } else { off });
        }
    };
    let own = |agreed, on| Notice::Assistant { agreed, on };
    tell(&new.assistant, &old.assistant, was.assistant, own, Notice::AssistantOff, Notice::AssistantOn);
    let own = |agreed, on| Notice::Search { agreed, on };
    tell(&new.search, &old.search, was.search, own, Notice::SearchOff, Notice::SearchOn);
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Party {
        key: AccountKey,
        device: Device,
    }
    fn party(id: i64, name: &str) -> Party {
        let key = AccountKey::random();
        let device = Device::new(&key, id, name).unwrap();
        Party { key, device }
    }
    impl Party {
        fn another_device(&self) -> Party {
            Party { key: self.key.clone(), device: Device::new(&self.key, self.device.user_id, &self.device.username).unwrap() }
        }
    }
    fn package(from: &Party, reader: &Party) -> KeyPackage {
        reader.device.read_key_package(&from.device.key_packages(1).unwrap()[0]).unwrap().1
    }
    fn text(t: &str) -> Content {
        Content::Text(t.into())
    }
    fn meta(p: &Party) -> Meta {
        p.device.chat("c").unwrap().meta
    }

    /// `by` makes a change; everyone in `others` applies it, `add` joins.
    fn change(by: &Party, others: &[&Party], add: &[&Party], remove: &[&Party], new: Option<Meta>) -> Vec<Notice> {
        let packages = add.iter().map(|p| package(p, by)).collect();
        let remove: Vec<_> = remove.iter().map(|p| p.device.id.clone()).collect();
        let c = by.device.commit("c", packages, &remove, new.as_ref()).unwrap();
        let ours = by.device.apply_own("c", &[]).unwrap();
        for o in others {
            assert_eq!(o.device.apply("c", &c.commit, &[]).unwrap().notices, ours.notices);
        }
        for p in add {
            p.device.join("c", c.welcome.as_ref().unwrap()).unwrap();
        }
        ours.notices
    }
    /// `by` tries a change that `other` must refuse.
    fn refused(by: &Party, other: &Party, add: &[&Party], remove: &[&Party], new: Option<Meta>) -> String {
        let packages = add.iter().map(|p| package(p, by)).collect();
        let remove: Vec<_> = remove.iter().map(|p| p.device.id.clone()).collect();
        let before = other.device.chat("c").unwrap();
        let c = by.device.commit_exactly("c", packages, &remove, new.as_ref()).unwrap();
        let Err(Refused::Broken(why)) = other.device.apply("c", &c.commit, &[]) else { panic!("it was accepted") };
        // The one who tried would refuse it as well, and nothing changed.
        assert!(by.device.apply_own("c", &[]).is_err());
        assert_eq!(other.device.chat("c").unwrap(), before);
        let group = by.device.group("c");
        group.unwrap().clear_pending_commit(by.device.provider.storage()).unwrap();
        why
    }
    fn hears(from: &Party, to: &[&Party], t: &str) {
        let (_, sealed) = from.device.encrypt("c", &text(t)).unwrap();
        for p in to {
            let (who, content, _) = p.device.decrypt("c", &sealed).unwrap();
            assert_eq!((who.user_id, content), (from.device.user_id, text(t)));
        }
    }
    fn group_of(people: &[&Party]) {
        people[0].device.create_chat("c", ChatKind::Group, "Club").unwrap();
        change(people[0], &[], &people[1..], &[], None);
    }

    #[test]
    fn two_people_talk_and_nobody_else_can_read() {
        let (ana, ben, eve) = (party(1, "ana"), party(2, "ben"), party(3, "eve"));
        ana.device.create_chat("c", ChatKind::Direct, "").unwrap();
        let notices = change(&ana, &[], &[&ben], &[], None);
        assert_eq!(notices, [Notice::Added { name: "ben".into() }]);
        hears(&ana, &[&ben], "hello");
        hears(&ben, &[&ana], "hi");

        let (_, sealed) = ana.device.encrypt("c", &text("a secret")).unwrap();
        assert!(!sealed.windows(8).any(|w| w == b"a secret"));
        assert!(eve.device.decrypt("c", &sealed).is_err());
        eve.device.create_chat("c", ChatKind::Direct, "").unwrap();
        assert!(eve.device.decrypt("c", &sealed).is_err());

        // The same message can't be delivered twice.
        assert!(ben.device.decrypt("c", &sealed).is_ok());
        assert!(ben.device.decrypt("c", &sealed).is_err());
        // Nor a changed one.
        let (_, mut sealed) = ana.device.encrypt("c", &text("pay 10")).unwrap();
        *sealed.last_mut().unwrap() ^= 1;
        assert!(ben.device.decrypt("c", &sealed).is_err());

        // A third person can't be brought into a chat for two.
        refused(&ana, &ben, &[&eve], &[], None);
        // Nor can one put the other out.
        refused(&ana, &ben, &[], &[&ben], None);
    }

    #[test]
    fn short_messages_look_the_same_length() {
        let ana = party(1, "ana");
        ana.device.create_chat("c", ChatKind::Group, "x").unwrap();
        let len = |t: &str| ana.device.encrypt("c", &text(t)).unwrap().1.len();
        assert_eq!(len("no"), len("yes, of course"));
    }

    #[test]
    fn groups_follow_their_rules() {
        let (ana, ben, cat, dan) = (party(1, "ana"), party(2, "ben"), party(3, "cat"), party(4, "dan"));
        group_of(&[&ana, &ben, &cat]);
        hears(&cat, &[&ana, &ben], "hello all");

        // Only admins add, remove, rename and choose admins.
        refused(&ben, &ana, &[&dan], &[], None);
        refused(&ben, &ana, &[], &[&cat], None);
        refused(&ben, &ana, &[], &[], Some(Meta { name: "Mine".into(), ..meta(&ben) }));
        refused(&ben, &ana, &[], &[], Some(Meta { admins: [1, 2].into(), ..meta(&ben) }));
        refused(&ana, &ben, &[], &[], Some(Meta { kind: ChatKind::Direct, ..meta(&ana) }));

        assert_eq!(change(&ana, &[&ben, &cat], &[], &[], Some(Meta { name: "Choir".into(), ..meta(&ana) })), [Notice::Renamed { name: "Choir".into() }]);
        assert_eq!(meta(&cat).name, "Choir");
        assert_eq!(change(&ana, &[&ben, &cat], &[], &[], Some(Meta { admins: [1, 2].into(), ..meta(&ana) })), [Notice::Admin { name: "ben".into(), now: true }]);
        change(&ben, &[&ana, &cat], &[&dan], &[], None);
        hears(&dan, &[&ana, &ben, &cat], "thanks");
        // Dan can't read what was said before.
        let (_, sealed) = ana.device.encrypt("c", &text("about dan")).unwrap();
        let c = ana.device.commit("c", vec![], &[dan.device.id.clone()], None).unwrap();
        assert_eq!(ana.device.apply_own("c", &[]).unwrap().notices, [Notice::Removed { name: "dan".into() }]);
        for p in [&ben, &cat] {
            p.device.decrypt("c", &sealed).unwrap();
            p.device.apply("c", &c.commit, &[]).unwrap();
        }
        assert!(dan.device.apply("c", &c.commit, &[]).unwrap().removed_us);
        assert!(!dan.device.has_chat("c"));
        let (_, after) = ana.device.encrypt("c", &text("dan is gone")).unwrap();
        assert!(dan.device.decrypt("c", &after).is_err());
        ben.device.decrypt("c", &after).unwrap();
    }

    #[test]
    fn a_chat_without_admins_is_not_stuck() {
        let (ana, ben, cat) = (party(1, "ana"), party(2, "ben"), party(3, "cat"));
        group_of(&[&ana, &ben, &cat]);
        // Ana leaves: the server lists the device as gone and Ben tidies up.
        let gone = [ana.device.id.clone()];
        let c = ben.device.commit("c", vec![], &gone, None).unwrap();
        // A refusal uses up the key, so it only counts on a copy.
        let copy = Device::load(&cat.device.save()).unwrap();
        assert!(copy.apply("c", &c.commit, &[]).is_err());
        assert_eq!(cat.device.apply("c", &c.commit, &gone).unwrap().notices, [Notice::Left { name: "ana".into() }]);
        ben.device.apply_own("c", &gone).unwrap();
        assert_eq!(cat.device.chat("c").unwrap().admins, [2, 3].into());
        change(&cat, &[&ben], &[], &[], Some(Meta { name: "Two".into(), ..meta(&cat) }));
    }

    #[test]
    fn the_assistant_needs_everybody() {
        let (ana, ben, cat) = (party(1, "ana"), party(2, "ben"), party(3, "cat"));
        group_of(&[&ana, &ben]);
        let on = |p: &Party| p.device.chat("c").unwrap().agreed.assistant;
        let with = |p: &Party, ids: &[i64]| Some(Meta { assistant: ids.iter().copied().collect(), ..meta(p) });

        // Nobody answers for someone else, admin or not.
        refused(&ana, &ben, &[], &[], with(&ana, &[1, 2]));
        assert_eq!(change(&ana, &[&ben], &[], &[], with(&ana, &[1])), [Notice::Assistant { agreed: true, on: false }]);
        assert!(!on(&ana) && !on(&ben));
        assert_eq!(change(&ben, &[&ana], &[], &[], with(&ben, &[1, 2])), [Notice::Assistant { agreed: true, on: true }]);
        assert!(on(&ana) && on(&ben));
        let (_, m) = ana.device.encrypt("c", &text("read me")).unwrap();
        assert!(ben.device.decrypt("c", &m).unwrap().2.assistant);

        // Someone joining turns it off until they agree too.
        refused(&ana, &ben, &[&cat], &[], with(&ana, &[1, 2, 3]));
        assert_eq!(change(&ana, &[&ben], &[&cat], &[], None), [Notice::Added { name: "cat".into() }, Notice::AssistantOff]);
        assert!(!on(&ana) && !on(&cat));
        let (_, m) = ana.device.encrypt("c", &text("private")).unwrap();
        assert!(!cat.device.decrypt("c", &m).unwrap().2.assistant);
        change(&cat, &[&ana, &ben], &[], &[], with(&cat, &[1, 2, 3]));
        assert!(on(&ben));
        // Anyone can turn it off.
        assert_eq!(change(&ben, &[&ana, &cat], &[], &[], with(&ben, &[1, 3])), [Notice::Assistant { agreed: false, on: false }]);
        assert!(!on(&ana));
        // If the only one against it goes, it comes on, and says so.
        let removed = change(&ana, &[&cat], &[], &[&ben], None);
        assert_eq!(removed, [Notice::Removed { name: "ben".into() }, Notice::AssistantOn]);
        assert!(on(&ana) && on(&cat));
    }

    #[test]
    fn searching_is_a_separate_question() {
        let (ana, ben, cat) = (party(1, "ana"), party(2, "ben"), party(3, "cat"));
        group_of(&[&ana, &ben]);
        let agreed = |p: &Party| p.device.chat("c").unwrap().agreed;
        let with = |p: &Party, ids: &[i64]| Some(Meta { search: ids.iter().copied().collect(), ..meta(p) });

        // Agreeing to one isn't agreeing to the other.
        change(&ana, &[&ben], &[], &[], Some(Meta { assistant: [1].into(), ..meta(&ana) }));
        change(&ben, &[&ana], &[], &[], Some(Meta { assistant: [1, 2].into(), ..meta(&ben) }));
        assert_eq!(agreed(&ana), Agreed { assistant: true, search: false });

        refused(&ana, &ben, &[], &[], with(&ana, &[1, 2]));
        assert_eq!(change(&ana, &[&ben], &[], &[], with(&ana, &[1])), [Notice::Search { agreed: true, on: false }]);
        assert_eq!(change(&ben, &[&ana], &[], &[], with(&ben, &[1, 2])), [Notice::Search { agreed: true, on: true }]);
        let (_, m) = ana.device.encrypt("c", &text("find me")).unwrap();
        assert!(ben.device.decrypt("c", &m).unwrap().2.search);

        refused(&ana, &ben, &[&cat], &[], with(&ana, &[1, 2, 3]));
        let joined = change(&ana, &[&ben], &[&cat], &[], None);
        assert_eq!(joined, [Notice::Added { name: "cat".into() }, Notice::AssistantOff, Notice::SearchOff]);
        assert_eq!(agreed(&cat), Agreed::default());
        // Settings from before this existed have nobody agreeing to it.
        let old: Meta = serde_json::from_str(r#"{"kind":"group","name":"x","admins":[1],"assistant":[1,2]}"#).unwrap();
        assert!(old.search.is_empty());
    }

    #[test]
    fn a_faked_search_agreement_is_refused_on_joining() {
        let (ana, ben) = (party(1, "ana"), party(2, "ben"));
        ana.device.create_chat("c", ChatKind::Group, "x").unwrap();
        let c = ana.device.commit_exactly("c", vec![package(&ben, &ana)], &[], Some(&Meta { search: [1, 2].into(), ..meta(&ana) })).unwrap();
        assert!(ben.device.join("c", &c.welcome.unwrap()).is_err());
    }

    #[test]
    fn a_faked_agreement_is_refused_on_joining() {
        let (ana, ben) = (party(1, "ana"), party(2, "ben"));
        ana.device.create_chat("c", ChatKind::Group, "x").unwrap();
        let c = ana.device.commit_exactly("c", vec![package(&ben, &ana)], &[], Some(&Meta { assistant: [1, 2].into(), ..meta(&ana) })).unwrap();
        assert!(ben.device.join("c", &c.welcome.unwrap()).is_err());
        assert!(!ben.device.has_chat("c"));
    }

    #[test]
    fn one_person_with_two_devices() {
        let (ana, ben) = (party(1, "ana"), party(2, "ben"));
        ana.device.create_chat("c", ChatKind::Direct, "").unwrap();
        change(&ana, &[], &[&ben], &[], None);
        let phone = ben.another_device();
        // No line in the chat: it's the same person.
        assert_eq!(change(&ben, &[&ana], &[&phone], &[], None), []);
        hears(&ana, &[&ben, &phone], "both of you");
        hears(&phone, &[&ana, &ben], "from my phone");
        assert_eq!(ana.device.chat("c").unwrap().people.len(), 2);
        // Ben may remove his own phone, though he's no admin.
        change(&ben, &[&ana], &[], &[&phone], None);
        hears(&ana, &[&ben], "phone gone");
    }

    #[test]
    fn a_new_identity_key_is_announced() {
        let (ana, ben) = (party(1, "ana"), party(2, "ben"));
        ana.device.create_chat("c", ChatKind::Direct, "").unwrap();
        change(&ana, &[], &[&ben], &[], None);
        let reset = party(2, "ben");
        let gone = [ben.device.id.clone()];
        ana.device.commit("c", vec![package(&reset, &ana)], &gone, None).unwrap();
        assert_eq!(ana.device.apply_own("c", &gone).unwrap().notices, [Notice::KeyChanged { name: "ben".into() }]);
        let code = |b: &Party| safety_code((1, &ana.key.identity_public()), (2, &b.key.identity_public()));
        assert_ne!(code(&ben), code(&reset));
        assert_eq!(code(&ben), safety_code((2, &ben.key.identity_public()), (1, &ana.key.identity_public())));
        assert_eq!(code(&ben).split(' ').count(), 12);
    }

    #[test]
    fn the_server_cannot_invent_a_device() {
        let (ana, ben) = (party(1, "ana"), party(2, "ben"));
        // A device that claims Ben's identity, signed by another key.
        let mut fake = party(2, "ben");
        let mut identity: Identity = serde_json::from_slice(BasicCredential::try_from(fake.device.credential.credential.clone()).unwrap().identity()).unwrap();
        identity.account = ben.key.identity_public();
        fake.device.credential.credential = BasicCredential::new(serde_json::to_vec(&identity).unwrap()).into();
        let bytes = fake.device.key_packages(1).unwrap().remove(0);
        assert!(ana.device.read_key_package(&bytes).is_err());
    }

    #[test]
    fn a_device_is_saved_and_loaded() {
        let (ana, ben) = (party(1, "ana"), party(2, "ben"));
        // A key package made before saving still works after.
        let kp = ben.device.key_packages(1).unwrap().remove(0);
        let ben = Party { device: Device::load(&ben.device.save()).unwrap(), key: ben.key };
        ana.device.create_chat("c", ChatKind::Direct, "").unwrap();
        let (_, kp) = ana.device.read_key_package(&kp).unwrap();
        let c = ana.device.commit("c", vec![kp], &[], None).unwrap();
        // Closing the browser before the server answers loses nothing.
        let ana = Party { device: Device::load(&ana.device.save()).unwrap(), key: ana.key };
        assert!(ana.device.chat("c").unwrap().waiting_commit);
        ana.device.apply_own("c", &[]).unwrap();
        ben.device.join("c", &c.welcome.unwrap()).unwrap();
        let ben = Party { device: Device::load(&ben.device.save()).unwrap(), key: ben.key };
        hears(&ana, &[&ben], "still here");
        hears(&ben, &[&ana], "me too");
        let saved = ana.device.save();
        assert!(Device::load(&saved[..saved.len() - 1]).is_none());
        assert!(Device::load(b"").is_none());
    }

    #[test]
    fn a_last_resort_package_works_more_than_once() {
        let (ana, ben, cat) = (party(1, "ana"), party(2, "ben"), party(3, "cat"));
        let bytes = cat.device.last_resort_package().unwrap();
        for (chat, by) in [("a", &ana), ("b", &ben)] {
            by.device.create_chat(chat, ChatKind::Direct, "").unwrap();
            let c = by.device.commit(chat, vec![by.device.read_key_package(&bytes).unwrap().1], &[], None).unwrap();
            by.device.apply_own(chat, &[]).unwrap();
            cat.device.join(chat, &c.welcome.unwrap()).unwrap();
        }
    }

    #[test]
    fn the_first_of_two_changes_wins() {
        let (ana, ben, cat) = (party(1, "ana"), party(2, "ben"), party(3, "cat"));
        group_of(&[&ana, &ben, &cat]);
        let agree = |p: &Party| p.device.commit("c", vec![], &[], Some(&Meta { assistant: [p.device.user_id].into(), ..meta(p) })).unwrap();
        let (first, second) = (agree(&ben), agree(&cat));
        assert_eq!(first.epoch, second.epoch);
        ben.device.apply_own("c", &[]).unwrap();
        // Cat's own is dropped, and can be made again on top.
        for p in [&ana, &cat] {
            p.device.apply("c", &first.commit, &[]).unwrap();
            assert!(!p.device.chat("c").unwrap().waiting_commit);
        }
        assert!(ana.device.apply("c", &second.commit, &[]).is_err());
        hears(&cat, &[&ana, &ben], "in step");
    }

    #[test]
    fn the_messages_key_is_wrapped_and_seals() {
        let key = AccountKey::random();
        let wrapped = key.wrap(&password_key(b"export"));
        assert_eq!(AccountKey::unwrap(&password_key(b"export"), &wrapped).unwrap().bytes(), key.bytes());
        assert!(AccountKey::unwrap(&password_key(b"other"), &wrapped).is_none());
        let sealed = key.seal("history/a", &"text");
        assert_eq!(key.open::<String>("history/a", &sealed).unwrap(), "text");
        assert!(key.open::<String>("history/b", &sealed).is_none());
        assert!(AccountKey::random().open::<String>("history/a", &sealed).is_none());
    }
}
