//! Server-only: accounts, OPAQUE login, sessions and remembered devices,
//! plus the gate that keeps every page and server function behind a login.
//!
//! The password never reaches the server: the browser runs OPAQUE (see
//! `auth.rs`) and, once logged in, sends only an unlock key derived from
//! the protocol's export key. That key unwraps the user's data key, which
//! is then kept in memory for the session (see `vault.rs`).

use crate::auth::Suite;
use crate::db::{Db, DeviceRow, Joined, Owner, UserRow, now_ms};
use crate::vault::{self, Key};
use actix_web::body::{BoxBody, MessageBody};
use actix_web::cookie::{Cookie, SameSite, time::Duration as CookieDuration};
use actix_web::dev::{ServiceRequest, ServiceResponse};
use actix_web::http::header::{self, HeaderValue};
use actix_web::middleware::Next;
use actix_web::{HttpMessage, HttpRequest, HttpResponse, web};
use opaque_ke::{
    CredentialFinalization, CredentialRequest, RegistrationRequest, RegistrationUpload, ServerLogin, ServerLoginParameters,
    ServerRegistration, ServerSetup,
};
use rand_core::OsRng;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const SESSION_COOKIE: &str = "terrarium_session";
pub const DEVICE_COOKIE: &str = "terrarium_device";

/// A session with no activity for this long ends.
const IDLE_TIMEOUT: Duration = Duration::from_secs(8 * 60 * 60);
/// "Keep me signed in" lasts this long after the device was last used.
const DEVICE_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// After re-entering the password, sensitive actions are allowed this long.
const ELEVATION: Duration = Duration::from_secs(5 * 60);
/// Time allowed between the two login messages.
const LOGIN_STATE_TTL: Duration = Duration::from_secs(2 * 60);
/// Failed attempts per username before it is paused, and for how long.
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// An invite works once, for this long.
pub const INVITE_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// A message the user can be shown as it is.
#[derive(Debug)]
pub struct AuthError(pub String);

impl AuthError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
    fn wrong() -> Self {
        Self::new("That username and password don't match.")
    }
    fn damaged() -> Self {
        Self::new("The request was damaged. Reload the page and try again.")
    }
    fn bad_invite() -> Self {
        Self::new("That invite doesn't work. It may have been used, withdrawn or expired: ask for a new one.")
    }
    fn name_taken() -> Self {
        Self::new("That username is taken. Choose another.")
    }
}

impl From<String> for AuthError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

/// The signed-in user, available to server functions (see [`current_user`]).
#[derive(Clone, Debug)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub key: Key,
    /// Hash of the session token, which identifies the session.
    session: [u8; 32],
    device_id: Option<String>,
}

impl User {
    pub fn owner(&self) -> Owner {
        Owner { id: self.id, key: self.key.clone() }
    }
}

struct Session {
    user_id: i64,
    username: String,
    key: Key,
    last_seen: Instant,
    elevated_until: Option<Instant>,
    device_id: Option<String>,
}

struct PendingLogin {
    state: ServerLogin<Suite>,
    user_id: Option<i64>,
    started: Instant,
}

struct Failures {
    count: u32,
    since: Instant,
}

/// Cookies a response must set or clear.
#[derive(Default)]
pub struct CookieJar(Vec<Cookie<'static>>);

impl CookieJar {
    fn session(&mut self, token: &[u8], secure: bool) {
        self.0.push(base_cookie(SESSION_COOKIE, vault::b64(token), secure).finish());
    }
    fn device(&mut self, id: &str, secret: &Key, secure: bool) {
        let value = format!("{id}.{}", vault::b64(secret.bytes()));
        self.0.push(base_cookie(DEVICE_COOKIE, value, secure).max_age(CookieDuration::milliseconds(DEVICE_LIFETIME_MS)).finish());
    }
    /// Clears the remembered-device cookie (its device was just forgotten).
    pub fn forget_device(secure: bool) -> Self {
        let mut jar = Self::default();
        jar.clear(DEVICE_COOKIE, secure);
        jar
    }
    fn clear(&mut self, name: &'static str, secure: bool) {
        self.0.push(base_cookie(name, String::new(), secure).max_age(CookieDuration::ZERO).finish());
    }
    pub fn headers(&self) -> impl Iterator<Item = HeaderValue> + '_ {
        self.0.iter().filter_map(|c| HeaderValue::from_str(&c.to_string()).ok())
    }
}

/// HttpOnly so page scripts can't read it; SameSite=Strict so other sites
/// can't make the browser send it.
fn base_cookie(name: &'static str, value: String, secure: bool) -> actix_web::cookie::CookieBuilder<'static> {
    Cookie::build(name, value).path("/").http_only(true).same_site(SameSite::Strict).secure(secure)
}

pub struct Accounts {
    setup: ServerSetup<Suite>,
    sessions: Mutex<HashMap<[u8; 32], Session>>,
    logins: Mutex<HashMap<String, PendingLogin>>,
    failures: Mutex<HashMap<String, Failures>>,
    has_users: AtomicBool,
}

/// What OPAQUE identifies an account by.
fn credential_id(username: &str) -> Vec<u8> {
    username.trim().to_lowercase().into_bytes()
}

fn password_context(user_id: i64) -> String {
    format!("terrarium/dk/password/{user_id}")
}
fn recovery_context(user_id: i64) -> String {
    format!("terrarium/dk/recovery/{user_id}")
}
fn device_context(user_id: i64, device_id: &str) -> String {
    format!("terrarium/dk/device/{user_id}/{device_id}")
}

fn hash_token(token: &[u8]) -> [u8; 32] {
    Sha256::digest(token).into()
}

/// An invite code is 16 random bytes in base64. Only its hash is stored, so
/// the database alone can't be used to join.
fn invite_hash(code: &str) -> Result<Vec<u8>, AuthError> {
    match vault::unb64(code.trim()) {
        Some(bytes) if bytes.len() == 16 => Ok(hash_token(&bytes).to_vec()),
        _ => Err(AuthError::bad_invite()),
    }
}

pub fn check_username(username: &str) -> Result<String, AuthError> {
    let name = username.trim();
    if name.is_empty() {
        return Err(AuthError::new("Choose a username."));
    }
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(AuthError::new("Usernames can be up to 64 characters, without control characters."));
    }
    Ok(name.to_string())
}

impl Accounts {
    /// Loads the server's OPAQUE key from beside the database, creating it
    /// on first run. TERRARIUM_KEY_FILE overrides the location.
    pub async fn load(db: &Db) -> Self {
        let path = std::env::var("TERRARIUM_KEY_FILE")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| db.dir().join("terrarium-server.key"));
        let users = db.user_count().await.unwrap_or_else(|e| panic!("{e}"));
        let setup = match std::fs::read(&path) {
            Ok(bytes) => ServerSetup::<Suite>::deserialize(&bytes)
                .unwrap_or_else(|e| panic!("{} is damaged ({e:?}); restore it from a backup", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if users > 0 {
                    eprintln!(
                        "WARNING: {} was missing, so a new one was made. Existing passwords no longer work: \
                         sign in with your recovery key to set a new one.",
                        path.display()
                    );
                }
                let setup = ServerSetup::<Suite>::new(&mut OsRng);
                write_private(&path, &setup.serialize()).unwrap_or_else(|e| panic!("Can't write {}: {e}", path.display()));
                setup
            }
            Err(e) => panic!("Can't read {}: {e}", path.display()),
        };
        println!("Accounts: {users} (server key {})", path.display());
        Self {
            setup,
            sessions: Mutex::new(HashMap::new()),
            logins: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            has_users: AtomicBool::new(users > 0),
        }
    }

    #[cfg(test)]
    fn for_tests() -> Self {
        Self {
            setup: ServerSetup::<Suite>::new(&mut OsRng),
            sessions: Mutex::new(HashMap::new()),
            logins: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            has_users: AtomicBool::new(false),
        }
    }

    pub fn needs_setup(&self) -> bool {
        !self.has_users.load(Ordering::Relaxed)
    }

    // ---------------- Rate limiting ----------------

    fn check_attempts(&self, username: &str) -> Result<(), AuthError> {
        let mut failures = self.failures.lock().unwrap();
        let key = username.trim().to_lowercase();
        if let Some(f) = failures.get(&key) {
            let elapsed = f.since.elapsed();
            if elapsed > FAILURE_WINDOW {
                failures.remove(&key);
            } else if f.count >= MAX_FAILURES {
                let minutes = (FAILURE_WINDOW - elapsed).as_secs().div_ceil(60);
                return Err(AuthError::new(format!(
                    "Too many attempts for this account. Try again in {minutes} minute{}.",
                    if minutes == 1 { "" } else { "s" }
                )));
            }
        }
        Ok(())
    }

    fn record_failure(&self, username: &str) {
        let mut failures = self.failures.lock().unwrap();
        let entry = failures.entry(username.trim().to_lowercase()).or_insert(Failures { count: 0, since: Instant::now() });
        entry.count += 1;
    }

    fn clear_failures(&self, username: &str) {
        self.failures.lock().unwrap().remove(&username.trim().to_lowercase());
    }

    // ---------------- First account ----------------

    pub fn setup_start(&self, username: &str, request: &[u8]) -> Result<Vec<u8>, AuthError> {
        if !self.needs_setup() {
            return Err(AuthError::new("Terrarium is already set up. Sign in instead."));
        }
        let username = check_username(username)?;
        self.registration_response(&username, request)
    }

    fn registration_response(&self, username: &str, request: &[u8]) -> Result<Vec<u8>, AuthError> {
        let request = RegistrationRequest::<Suite>::deserialize(request).map_err(|_| AuthError::damaged())?;
        let start = ServerRegistration::<Suite>::start(&self.setup, request, &credential_id(username)).map_err(|_| AuthError::damaged())?;
        Ok(start.message.serialize().to_vec())
    }

    fn password_file(upload: &[u8]) -> Result<Vec<u8>, AuthError> {
        let upload = RegistrationUpload::<Suite>::deserialize(upload).map_err(|_| AuthError::damaged())?;
        Ok(ServerRegistration::<Suite>::finish(upload).serialize().to_vec())
    }

    /// Creates the first account, gives it any data stored before accounts
    /// existed, and returns its id, data key and recovery key text.
    pub async fn setup_finish(&self, db: &Db, username: &str, upload: &[u8], unlock: &[u8]) -> Result<(i64, String, Key, String), AuthError> {
        if !self.needs_setup() {
            return Err(AuthError::new("Terrarium is already set up. Sign in instead."));
        }
        let username = check_username(username)?;
        let password_file = Self::password_file(upload)?;
        let unlock = Key::from_slice(unlock).ok_or_else(AuthError::damaged)?;
        let (data_key, recovery) = (Key::random(), Key::random());
        let wrap = {
            let (data_key, recovery) = (data_key.clone(), recovery.clone());
            move |id| (unlock.wrap(&password_context(id), &data_key), recovery.wrap(&recovery_context(id), &data_key))
        };
        let id = db
            .create_first_user(username.clone(), password_file, wrap)
            .await?
            .ok_or_else(|| AuthError::new("Terrarium is already set up. Sign in instead."))?;
        self.has_users.store(true, Ordering::Relaxed);
        let (notes, events) = db.claim_legacy_data(Owner { id, key: data_key.clone() }).await?;
        if notes + events > 0 {
            println!("Encrypted {notes} existing notes and {events} events for {username}");
        }
        Ok((id, username, data_key, vault::recovery_text(&recovery)))
    }

    // ---------------- Joining with an invite ----------------

    /// First message of joining: checks the invite and the name before the
    /// browser goes on to choose the password.
    pub async fn join_start(&self, db: &Db, code: &str, username: &str, request: &[u8]) -> Result<Vec<u8>, AuthError> {
        let hash = invite_hash(code)?;
        let username = check_username(username)?;
        if !db.invite_is_valid(hash).await? {
            return Err(AuthError::bad_invite());
        }
        if db.user_by_name(username.clone()).await?.is_some() {
            return Err(AuthError::name_taken());
        }
        self.registration_response(&username, request)
    }

    /// Creates the account and uses up the invite. Returns the new id,
    /// username, data key and recovery key text, like [`Self::setup_finish`].
    pub async fn join_finish(
        &self,
        db: &Db,
        code: &str,
        username: &str,
        upload: &[u8],
        unlock: &[u8],
    ) -> Result<(i64, String, Key, String), AuthError> {
        let hash = invite_hash(code)?;
        let username = check_username(username)?;
        let password_file = Self::password_file(upload)?;
        let unlock = Key::from_slice(unlock).ok_or_else(AuthError::damaged)?;
        let (data_key, recovery) = (Key::random(), Key::random());
        let wrap = {
            let (data_key, recovery) = (data_key.clone(), recovery.clone());
            move |id| (unlock.wrap(&password_context(id), &data_key), recovery.wrap(&recovery_context(id), &data_key))
        };
        match db.create_invited_user(hash, username.clone(), password_file, wrap).await? {
            Joined::Created(id) => Ok((id, username, data_key, vault::recovery_text(&recovery))),
            Joined::BadInvite => Err(AuthError::bad_invite()),
            Joined::NameTaken => Err(AuthError::name_taken()),
        }
    }

    // ---------------- People (admin only) ----------------

    pub async fn is_admin(&self, db: &Db, user: &User) -> Result<bool, AuthError> {
        Ok(db.user_by_id(user.id).await?.is_some_and(|row| row.admin))
    }

    async fn require_admin(&self, db: &Db, user: &User) -> Result<(), AuthError> {
        if self.is_admin(db, user).await? { Ok(()) } else { Err(AuthError::new("Only the admin can do this.")) }
    }

    /// Makes a one-time invite and returns its code, which is shown once.
    pub async fn create_invite(&self, db: &Db, user: &User) -> Result<String, AuthError> {
        self.require_admin(db, user).await?;
        self.require_elevated(user)?;
        let code = vault::random_bytes::<16>();
        db.add_invite(user.id, hash_token(&code).to_vec(), now_ms() + INVITE_LIFETIME_MS).await?;
        Ok(vault::b64(&code))
    }

    pub async fn revoke_invite(&self, db: &Db, user: &User, id: i64) -> Result<(), AuthError> {
        self.require_admin(db, user).await?;
        Ok(db.revoke_invite(id).await?)
    }

    /// Deletes another account and everything in it, and signs it out.
    pub async fn remove_member(&self, db: &Db, user: &User, member_id: i64) -> Result<(), AuthError> {
        self.require_admin(db, user).await?;
        self.require_elevated(user)?;
        if member_id == user.id || !db.remove_member(member_id).await? {
            return Err(AuthError::new("That account can't be removed."));
        }
        self.end_sessions(member_id, None);
        Ok(())
    }

    // ---------------- Login ----------------

    /// First login message. Unknown usernames get a believable fake answer,
    /// so the response doesn't reveal which accounts exist.
    pub async fn login_start(&self, db: &Db, username: &str, request: &[u8]) -> Result<(String, Vec<u8>), AuthError> {
        let username = check_username(username)?;
        self.check_attempts(&username)?;
        // A wrong password fails in the browser, which then never sends the
        // second message, so every start counts as an attempt. A successful
        // login clears the count.
        self.record_failure(&username);
        let row = db.user_by_name(username.clone()).await?;
        let file = row.as_ref().and_then(|r| ServerRegistration::<Suite>::deserialize(&r.password_file).ok());
        let request = CredentialRequest::<Suite>::deserialize(request).map_err(|_| AuthError::damaged())?;
        let start = ServerLogin::start(
            &mut OsRng,
            &self.setup,
            file,
            request,
            &credential_id(&username),
            ServerLoginParameters::default(),
        )
        .map_err(|_| AuthError::damaged())?;
        let id = vault::b64(&vault::random_bytes::<16>());
        let mut logins = self.logins.lock().unwrap();
        logins.retain(|_, p| p.started.elapsed() < LOGIN_STATE_TTL);
        logins.insert(
            id.clone(),
            PendingLogin { state: start.state, user_id: row.map(|r| r.id), started: Instant::now() },
        );
        Ok((id, start.message.serialize().to_vec()))
    }

    /// Second login message: checks the browser's proof and unwraps the
    /// data key with the unlock key it sent.
    pub async fn login_finish(&self, db: &Db, login_id: &str, finalization: &[u8], unlock: &[u8]) -> Result<(UserRow, Key), AuthError> {
        let pending = self
            .logins
            .lock()
            .unwrap()
            .remove(login_id)
            .filter(|p| p.started.elapsed() < LOGIN_STATE_TTL)
            .ok_or_else(|| AuthError::new("The sign-in took too long. Try again."))?;
        let Some(user_id) = pending.user_id else { return Err(AuthError::wrong()) };
        let finalization = CredentialFinalization::<Suite>::deserialize(finalization).map_err(|_| AuthError::damaged())?;
        if pending.state.finish(finalization, ServerLoginParameters::default()).is_err() {
            return Err(AuthError::wrong());
        }
        let row = db.user_by_id(user_id).await?.ok_or_else(AuthError::wrong)?;
        let unlock = Key::from_slice(unlock).ok_or_else(AuthError::damaged)?;
        let data_key = unlock.unwrap_key(&password_context(row.id), &row.dk_password).map_err(|_| AuthError::wrong())?;
        self.clear_failures(&row.username);
        Ok((row, data_key))
    }

    // ---------------- Recovery ----------------

    async fn check_recovery(&self, db: &Db, username: &str, recovery: &str) -> Result<(UserRow, Key), AuthError> {
        let username = check_username(username)?;
        self.check_attempts(&username)?;
        let wrong = || AuthError::new("That username and recovery key don't match.");
        let row = db.user_by_name(username.clone()).await?;
        let found = row.zip(vault::parse_recovery(recovery)).and_then(|(row, key)| {
            let data_key = key.unwrap_key(&recovery_context(row.id), &row.dk_recovery).ok()?;
            Some((row, data_key))
        });
        match found {
            Some(found) => Ok(found),
            None => {
                self.record_failure(&username);
                Err(wrong())
            }
        }
    }

    pub async fn recover_start(&self, db: &Db, username: &str, recovery: &str, request: &[u8]) -> Result<Vec<u8>, AuthError> {
        let (row, _) = self.check_recovery(db, username, recovery).await?;
        self.registration_response(&row.username, request)
    }

    /// Sets a new password with the recovery key, then replaces the recovery
    /// key (it has been typed somewhere now). Every session and remembered
    /// device of the account is signed out.
    pub async fn recover_finish(
        &self,
        db: &Db,
        username: &str,
        recovery: &str,
        upload: &[u8],
        unlock: &[u8],
    ) -> Result<(UserRow, Key, String), AuthError> {
        let (row, data_key) = self.check_recovery(db, username, recovery).await?;
        let unlock = Key::from_slice(unlock).ok_or_else(AuthError::damaged)?;
        db.set_password(row.id, Self::password_file(upload)?, unlock.wrap(&password_context(row.id), &data_key)).await?;
        let new_recovery = Key::random();
        db.set_recovery(row.id, new_recovery.wrap(&recovery_context(row.id), &data_key)).await?;
        self.end_sessions(row.id, None);
        self.clear_failures(&row.username);
        Ok((row, data_key, vault::recovery_text(&new_recovery)))
    }

    // ---------------- Sessions and devices ----------------

    /// Starts a session and, if asked, remembers this device. Returns the
    /// cookies to set.
    #[allow(clippy::too_many_arguments)]
    pub async fn sign_in(
        &self,
        db: &Db,
        user_id: i64,
        username: String,
        data_key: Key,
        remember: bool,
        user_agent: &str,
        secure: bool,
    ) -> Result<CookieJar, AuthError> {
        let mut jar = CookieJar::default();
        let device_id = if remember {
            let id = vault::b64(&vault::random_bytes::<16>());
            let secret = Key::random();
            let now = now_ms();
            db.add_device(DeviceRow {
                id: id.clone(),
                user_id,
                wrapped_dk: secret.wrap(&device_context(user_id, &id), &data_key),
                label: device_label(user_agent),
                created_ms: now,
                last_used_ms: now,
                expires_ms: now + DEVICE_LIFETIME_MS,
            })
            .await?;
            jar.device(&id, &secret, secure);
            Some(id)
        } else {
            jar.clear(DEVICE_COOKIE, secure);
            None
        };
        let token = self.new_session(user_id, username, data_key, device_id);
        jar.session(&token, secure);
        Ok(jar)
    }

    fn new_session(&self, user_id: i64, username: String, key: Key, device_id: Option<String>) -> [u8; 32] {
        let token = vault::random_bytes::<32>();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| s.last_seen.elapsed() < IDLE_TIMEOUT);
        sessions.insert(
            hash_token(&token),
            Session { user_id, username, key, last_seen: Instant::now(), elevated_until: None, device_id },
        );
        token
    }

    /// Whether the session a user came with is still going, without
    /// counting as activity.
    pub fn is_session(&self, user: &User) -> bool {
        self.sessions.lock().unwrap().get(&user.session).is_some_and(|s| s.last_seen.elapsed() < IDLE_TIMEOUT)
    }

    /// `active`: count this as activity, which keeps the session going.
    fn session_user(&self, token: &[u8], active: bool) -> Option<User> {
        let hash = hash_token(token);
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions.get_mut(&hash)?;
        if session.last_seen.elapsed() > IDLE_TIMEOUT {
            sessions.remove(&hash);
            return None;
        }
        if active {
            session.last_seen = Instant::now();
        }
        Some(User {
            id: session.user_id,
            username: session.username.clone(),
            key: session.key.clone(),
            session: hash,
            device_id: session.device_id.clone(),
        })
    }

    /// Restores a session from a remembered device's cookie
    /// ("id.secret"), extending the device's 30 days.
    async fn device_user(&self, db: &Db, cookie: &str, secure: bool) -> Option<(User, CookieJar)> {
        let (id, secret) = cookie.split_once('.')?;
        let secret = Key::from_slice(&vault::unb64(secret)?)?;
        let device = db.device(id.to_string()).await.ok()??;
        if device.expires_ms < now_ms() {
            let _ = db.remove_device(device.user_id, device.id).await;
            return None;
        }
        let data_key = secret.unwrap_key(&device_context(device.user_id, &device.id), &device.wrapped_dk).ok()?;
        let row = db.user_by_id(device.user_id).await.ok()??;
        let _ = db.touch_device(device.id.clone(), now_ms() + DEVICE_LIFETIME_MS).await;
        let token = self.new_session(row.id, row.username, data_key, Some(device.id.clone()));
        let mut jar = CookieJar::default();
        jar.session(&token, secure);
        jar.device(&device.id, &secret, secure);
        Some((self.session_user(&token, true)?, jar))
    }

    /// Ends this session and forgets this device, so the password is needed
    /// next time ("Lock").
    pub async fn sign_out(&self, db: &Db, req: &HttpRequest) -> CookieJar {
        let secure = is_secure(req);
        if let Some(token) = req.cookie(SESSION_COOKIE).and_then(|c| vault::unb64(c.value())) {
            self.sessions.lock().unwrap().remove(&hash_token(&token));
        }
        // Only a cookie holding the device's secret can forget it.
        if let Some(cookie) = req.cookie(DEVICE_COOKIE)
            && let Some((id, secret)) = cookie.value().split_once('.')
            && let Some(secret) = vault::unb64(secret).and_then(|s| Key::from_slice(&s))
            && let Ok(Some(device)) = db.device(id.to_string()).await
            && secret.unwrap_key(&device_context(device.user_id, &device.id), &device.wrapped_dk).is_ok()
        {
            let _ = db.remove_device(device.user_id, device.id).await;
        }
        let mut jar = CookieJar::default();
        jar.clear(SESSION_COOKIE, secure);
        jar.clear(DEVICE_COOKIE, secure);
        jar
    }

    /// Ends the user's sessions, except `keep`.
    fn end_sessions(&self, user_id: i64, keep: Option<[u8; 32]>) {
        self.sessions.lock().unwrap().retain(|hash, s| s.user_id != user_id || Some(*hash) == keep);
    }

    fn end_device_sessions(&self, user_id: i64, device_id: &str) {
        self.sessions.lock().unwrap().retain(|_, s| s.user_id != user_id || s.device_id.as_deref() != Some(device_id));
    }

    // ---------------- Sensitive actions ----------------

    /// Confirms the password again (a full OPAQUE login for the same user),
    /// allowing sensitive actions for a few minutes.
    pub async fn reauthenticate(&self, db: &Db, user: &User, login_id: &str, finalization: &[u8], unlock: &[u8]) -> Result<(), AuthError> {
        let (row, _) = self.login_finish(db, login_id, finalization, unlock).await?;
        if row.id != user.id {
            return Err(AuthError::wrong());
        }
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&user.session) {
            s.elevated_until = Some(Instant::now() + ELEVATION);
        }
        Ok(())
    }

    pub fn is_elevated(&self, user: &User) -> bool {
        self.sessions.lock().unwrap().get(&user.session).and_then(|s| s.elevated_until).is_some_and(|t| t > Instant::now())
    }

    fn require_elevated(&self, user: &User) -> Result<(), AuthError> {
        if self.is_elevated(user) {
            Ok(())
        } else {
            Err(AuthError::new("Enter your password again to do this."))
        }
    }

    pub fn change_password_start(&self, user: &User, request: &[u8]) -> Result<Vec<u8>, AuthError> {
        self.require_elevated(user)?;
        self.registration_response(&user.username, request)
    }

    /// Sets the new password. Other sessions and every remembered device are
    /// signed out; this session stays.
    pub async fn change_password_finish(&self, db: &Db, user: &User, upload: &[u8], unlock: &[u8]) -> Result<(), AuthError> {
        self.require_elevated(user)?;
        let unlock = Key::from_slice(unlock).ok_or_else(AuthError::damaged)?;
        db.set_password(user.id, Self::password_file(upload)?, unlock.wrap(&password_context(user.id), &user.key)).await?;
        self.end_sessions(user.id, Some(user.session));
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&user.session) {
            s.device_id = None;
        }
        Ok(())
    }

    /// Replaces the recovery key; the old one stops working.
    pub async fn new_recovery_key(&self, db: &Db, user: &User) -> Result<String, AuthError> {
        self.require_elevated(user)?;
        let recovery = Key::random();
        db.set_recovery(user.id, recovery.wrap(&recovery_context(user.id), &user.key)).await?;
        Ok(vault::recovery_text(&recovery))
    }

    pub async fn forget_device(&self, db: &Db, user: &User, device_id: &str) -> Result<(), AuthError> {
        self.require_elevated(user)?;
        db.remove_device(user.id, device_id.to_string()).await?;
        self.end_device_sessions(user.id, device_id);
        Ok(())
    }

    /// Signs out every other session and remembered device.
    pub async fn sign_out_others(&self, db: &Db, user: &User) -> Result<(), AuthError> {
        self.require_elevated(user)?;
        db.remove_devices_except(user.id, user.device_id.clone()).await?;
        self.end_sessions(user.id, Some(user.session));
        Ok(())
    }

    pub fn current_device(user: &User) -> Option<&str> {
        user.device_id.as_deref()
    }
}

/// Writes a file only its owner can read.
fn write_private(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options.open(path)?.write_all(bytes)
}

/// "Safari on macOS", "Firefox on Windows"… for the list of devices.
pub fn device_label(user_agent: &str) -> String {
    let ua = user_agent.to_lowercase();
    let browser = if ua.contains("edg/") {
        "Edge"
    } else if ua.contains("firefox/") {
        "Firefox"
    } else if ua.contains("chrome/") || ua.contains("crios/") {
        "Chrome"
    } else if ua.contains("safari/") {
        "Safari"
    } else {
        "A browser"
    };
    let system = if ua.contains("iphone") || ua.contains("ipad") {
        "iOS"
    } else if ua.contains("android") {
        "Android"
    } else if ua.contains("mac os") {
        "macOS"
    } else if ua.contains("windows") {
        "Windows"
    } else if ua.contains("linux") {
        "Linux"
    } else {
        "an unknown system"
    };
    format!("{browser} on {system}")
}

pub fn is_secure(req: &HttpRequest) -> bool {
    req.connection_info().scheme() == "https"
}

pub fn user_agent(req: &HttpRequest) -> String {
    req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string()
}

// ======================================================================
// Server function helpers
// ======================================================================

/// The signed-in user in a server function.
pub async fn current_user() -> Result<User, leptos::prelude::ServerFnError> {
    let req = request().await?;
    let user = req.extensions().get::<User>().cloned();
    user.ok_or_else(|| leptos::prelude::ServerFnError::new("You're signed out. Reload the page to sign in again."))
}

pub async fn request() -> Result<HttpRequest, leptos::prelude::ServerFnError> {
    leptos_actix::extract::<HttpRequest>().await.map_err(|e| leptos::prelude::ServerFnError::new(e.to_string()))
}

/// Adds cookies to a server function's response.
pub fn set_cookies(jar: &CookieJar) {
    if let Some(response) = leptos::prelude::use_context::<leptos_actix::ResponseOptions>() {
        for value in jar.headers() {
            response.append_header(header::SET_COOKIE, value);
        }
    }
}

// ======================================================================
// The gate
// ======================================================================

/// Pages that work without signing in.
const PUBLIC_PAGES: [&str; 4] = ["/login", "/setup", "/recover", "/join"];

fn is_public(path: &str) -> bool {
    PUBLIC_PAGES.contains(&path)
        || path.starts_with("/api/auth/")
        || path.starts_with("/pkg/")
        // Static files at the root, such as /favicon.svg.
        || (path.rfind('/') == Some(0) && path.contains('.'))
}

/// Whether a request came from Terrarium's own pages. Browsers always say
/// where a WebSocket comes from, so for those it's `required`.
pub fn same_origin(req: &HttpRequest, required: bool) -> bool {
    match req.headers().get(header::ORIGIN).map(|o| o.to_str().unwrap_or("")) {
        Some(origin) => origin == format!("{}://{}", req.connection_info().scheme(), req.connection_info().host()),
        None => !required,
    }
}

/// In front of every request: rejects requests sent from other sites,
/// finds the session (or restores one from a remembered device), and sends
/// anyone not signed in to the login page.
pub async fn gate(req: ServiceRequest, next: Next<impl MessageBody + 'static>) -> Result<ServiceResponse<BoxBody>, actix_web::Error> {
    let state = req.app_data::<web::Data<crate::server::AppState>>().cloned().expect("AppState is registered");
    let accounts = &state.accounts;
    let path = req.path().to_string();
    let secure = req.connection_info().scheme() == "https";

    // Browsers say where a request came from; anything changing data must
    // come from Terrarium's own pages.
    if !matches!(*req.method(), actix_web::http::Method::GET | actix_web::http::Method::HEAD) {
        if !same_origin(req.request(), false) {
            return Ok(req.into_response(HttpResponse::Forbidden().body("Requests from other sites aren't allowed.")));
        }
    }

    let mut jar = None;
    let mut user = req.cookie(SESSION_COOKIE).and_then(|c| vault::unb64(c.value())).and_then(|t| accounts.session_user(&t, !path.starts_with("/api/background/")));
    if user.is_none()
        && let Some(cookie) = req.cookie(DEVICE_COOKIE)
    {
        match accounts.device_user(&state.db, cookie.value(), secure).await {
            Some((u, cookies)) => {
                user = Some(u);
                jar = Some(cookies);
            }
            None => jar = Some(CookieJar::forget_device(secure)),
        }
    }

    let response = match (&user, is_public(&path)) {
        (Some(_), _) if PUBLIC_PAGES.contains(&path.as_str()) => {
            req.into_response(HttpResponse::SeeOther().insert_header((header::LOCATION, "/")).finish())
        }
        (None, false) if path.starts_with("/api/") => {
            req.into_response(HttpResponse::Unauthorized().body("You're signed out. Reload the page to sign in again."))
        }
        (None, false) => {
            let target = if accounts.needs_setup() {
                "/setup".to_string()
            } else {
                let here = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
                if here == "/" { "/login".into() } else { format!("/login?next={}", crate::search::encode(here)) }
            };
            req.into_response(HttpResponse::SeeOther().insert_header((header::LOCATION, target)).finish())
        }
        _ => {
            if let Some(u) = user {
                req.extensions_mut().insert(u);
            }
            next.call(req).await?.map_into_boxed_body()
        }
    };
    let mut response = response;
    if let Some(jar) = jar {
        for value in jar.headers() {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_paths() {
        for p in ["/login", "/setup", "/recover", "/join", "/api/auth/login_start", "/pkg/terrarium.js", "/favicon.svg"] {
            assert!(is_public(p), "{p}");
        }
        for p in ["/", "/notes", "/notes/3", "/api/list_notes123", "/api/account/info", "/login/x", "/calendar/2026-12-07"] {
            assert!(!is_public(p), "{p}");
        }
    }

    use opaque_ke::{
        ClientLogin, ClientLoginFinishParameters, ClientRegistration, ClientRegistrationFinishParameters, CredentialResponse,
        RegistrationResponse,
    };

    /// What the browser does to register: returns (upload, unlock key).
    async fn register(password: &str, respond: impl AsyncFnOnce(Vec<u8>) -> Result<Vec<u8>, AuthError>) -> (Vec<u8>, Vec<u8>) {
        let start = ClientRegistration::<Suite>::start(&mut OsRng, password.as_bytes()).unwrap();
        let response = respond(start.message.serialize().to_vec()).await.unwrap();
        let finish = start
            .state
            .finish(
                &mut OsRng,
                password.as_bytes(),
                RegistrationResponse::deserialize(&response).unwrap(),
                ClientRegistrationFinishParameters::default(),
            )
            .unwrap();
        (finish.message.serialize().to_vec(), crate::auth::tests_unlock_key(&finish.export_key))
    }

    /// What the browser does to log in. None if the password is wrong.
    async fn login(accounts: &Accounts, db: &Db, username: &str, password: &str) -> Option<(UserRow, Key)> {
        let start = ClientLogin::<Suite>::start(&mut OsRng, password.as_bytes()).unwrap();
        let (id, response) = accounts.login_start(db, username, &start.message.serialize()).await.unwrap();
        let finish = start
            .state
            .finish(&mut OsRng, password.as_bytes(), CredentialResponse::deserialize(&response).unwrap(), ClientLoginFinishParameters::default())
            .ok()?;
        let unlock = crate::auth::tests_unlock_key(&finish.export_key);
        Some(accounts.login_finish(db, &id, &finish.message.serialize(), &unlock).await.unwrap())
    }

    #[test]
    fn account_lifecycle() {
        actix_web::rt::System::new().block_on(async {
            let db = Db::in_memory();
            let accounts = Accounts::for_tests();
            assert!(accounts.needs_setup());

            let (upload, unlock) = register("correct horse battery", async |r| accounts.setup_start("Rodri", &r)).await;
            let (id, name, data_key, recovery) = accounts.setup_finish(&db, "Rodri", &upload, &unlock).await.unwrap();
            assert_eq!((id, name.as_str()), (1, "Rodri"));
            assert!(!accounts.needs_setup());
            assert!(accounts.setup_start("someone", &[]).is_err(), "only the first account comes from setup");

            // The right password unlocks the same data key; usernames ignore case.
            let (row, key) = login(&accounts, &db, "rodri", "correct horse battery").await.unwrap();
            assert_eq!((row.id, key.bytes()), (1, data_key.bytes()));
            // A wrong password fails in the "browser", and so does an unknown user.
            assert!(login(&accounts, &db, "Rodri", "wrong horse battery").await.is_none());
            assert!(login(&accounts, &db, "nobody", "correct horse battery").await.is_none());

            // A remembered device brings the session back after a restart.
            let jar = accounts.sign_in(&db, 1, "Rodri".into(), key, true, "Safari/1 Mac OS", false).await.unwrap();
            let device = jar.0.iter().find(|c| c.name() == DEVICE_COOKIE).unwrap().value().to_string();
            let restarted = Accounts::for_tests();
            let (user, _) = restarted.device_user(&db, &device, false).await.unwrap();
            assert_eq!(user.key.bytes(), data_key.bytes());
            // Changed at its start: the last letter also holds two spare bits,
            // so another letter there can still spell the same secret.
            let (device_id, secret) = device.split_once('.').unwrap();
            let other = if secret.starts_with('A') { "B" } else { "A" };
            assert!(restarted.device_user(&db, &format!("{device_id}.{other}{}", &secret[1..]), false).await.is_none());

            // The recovery key sets a new password, signs devices out, and is replaced.
            assert!(accounts.recover_start(&db, "Rodri", "AAAA-BBBB", &[]).await.is_err());
            let (upload, unlock) = register("a brand new password", async |r| accounts.recover_start(&db, "Rodri", &recovery, &r).await).await;
            let (_, recovered_key, new_recovery) = accounts.recover_finish(&db, "Rodri", &recovery, &upload, &unlock).await.unwrap();
            assert_eq!(recovered_key.bytes(), data_key.bytes());
            assert_ne!(new_recovery, recovery);
            assert!(accounts.recover_start(&db, "Rodri", &recovery, &[]).await.is_err(), "the used recovery key stops working");
            assert!(restarted.device_user(&db, &device, false).await.is_none(), "devices are forgotten");
            assert!(login(&accounts, &db, "Rodri", "correct horse battery").await.is_none());
            let (_, key) = login(&accounts, &db, "Rodri", "a brand new password").await.unwrap();
            assert_eq!(key.bytes(), data_key.bytes());
        });
    }

    #[test]
    fn invites_add_accounts_and_the_admin_can_remove_them() {
        actix_web::rt::System::new().block_on(async {
            let db = Db::in_memory();
            let accounts = Accounts::for_tests();
            let (upload, unlock) = register("correct horse battery", async |r| accounts.setup_start("Rodri", &r)).await;
            let (id, name, key, _) = accounts.setup_finish(&db, "Rodri", &upload, &unlock).await.unwrap();
            let admin = accounts.session_user(&accounts.new_session(id, name, key.clone(), None), true).unwrap();
            assert!(accounts.is_admin(&db, &admin).await.unwrap());

            // Inviting needs the password again.
            assert!(accounts.create_invite(&db, &admin).await.is_err());
            accounts.sessions.lock().unwrap().get_mut(&admin.session).unwrap().elevated_until = Some(Instant::now() + ELEVATION);
            let code = accounts.create_invite(&db, &admin).await.unwrap();

            assert!(accounts.join_start(&db, "not-a-code", "Ana", &[]).await.is_err());
            assert!(accounts.join_start(&db, &code, "rodri", &[]).await.unwrap_err().0.contains("taken"));
            let (upload, unlock) = register("ana's long password", async |r| accounts.join_start(&db, &code, "Ana", &r).await).await;
            let (ana_id, _, ana_key, _) = accounts.join_finish(&db, &code, "Ana", &upload, &unlock).await.unwrap();
            assert_ne!(ana_id, id);
            assert_ne!(ana_key.bytes(), key.bytes(), "each account has its own data key");
            assert!(accounts.join_start(&db, &code, "Eve", &[]).await.is_err(), "an invite works once");

            // Ana signs in with her own password; she can't invite or remove anyone.
            let (row, k) = login(&accounts, &db, "ana", "ana's long password").await.unwrap();
            assert_eq!((row.id, row.admin, k.bytes()), (ana_id, false, ana_key.bytes()));
            let ana = accounts.session_user(&accounts.new_session(ana_id, "Ana".into(), k, None), true).unwrap();
            accounts.sessions.lock().unwrap().get_mut(&ana.session).unwrap().elevated_until = Some(Instant::now() + ELEVATION);
            assert!(accounts.create_invite(&db, &ana).await.is_err());
            assert!(accounts.remove_member(&db, &ana, id).await.is_err());

            // The admin removes Ana: she's signed out and can't sign in again.
            assert!(accounts.remove_member(&db, &admin, admin.id).await.is_err(), "not yourself");
            accounts.remove_member(&db, &admin, ana_id).await.unwrap();
            assert!(accounts.sessions.lock().unwrap().values().all(|s| s.user_id != ana_id), "Ana is signed out");
            assert!(login(&accounts, &db, "Ana", "ana's long password").await.is_none());
        });
    }

    #[test]
    fn guessing_is_paused_after_ten_attempts() {
        actix_web::rt::System::new().block_on(async {
            let db = Db::in_memory();
            let accounts = Accounts::for_tests();
            for _ in 0..MAX_FAILURES {
                assert!(login(&accounts, &db, "victim", "guess").await.is_none());
            }
            let start = ClientLogin::<Suite>::start(&mut OsRng, b"guess").unwrap();
            let blocked = accounts.login_start(&db, "Victim", &start.message.serialize()).await.unwrap_err();
            assert!(blocked.0.contains("Too many attempts"), "{}", blocked.0);
        });
    }

    #[test]
    fn device_labels() {
        let mac_safari = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.0 Safari/605.1.15";
        assert_eq!(device_label(mac_safari), "Safari on macOS");
        let win_chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";
        assert_eq!(device_label(win_chrome), "Chrome on Windows");
    }
}
