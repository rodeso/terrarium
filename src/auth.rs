//! Accounts: first-run setup, joining with an invite, sign in, recovery and
//! the Account page, with their server functions.
//!
//! Sign-in uses OPAQUE (RFC 9807): the browser proves it knows the password
//! without ever sending it. Both sides run the protocol with the cipher
//! suite below; the browser then derives an "unlock key" from OPAQUE's
//! export key and sends only that, which the server uses to unwrap the
//! user's data key (see `accounts.rs` and `vault.rs`).
//!
//! Server functions under /api/auth/ work without a session (they're how
//! you get one); everything else needs one.

use crate::calculator::format_time;
use crate::chat::error_text;
use crate::e2ee::password_key;
use crate::messaging::WrappedKey;
use crate::messenger;
use crate::vault::Key;
use leptos::prelude::*;
use leptos::server_fn::codec::Json;
use leptos::task::spawn_local;
use leptos_meta::Title;
use leptos_router::hooks::use_query_map;
use opaque_ke::{
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration, ClientRegistrationFinishParameters,
    CredentialResponse, RegistrationResponse,
};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};

/// OPAQUE's building blocks: Ristretto255 for the oblivious function and
/// the key exchange, SHA-512, and Argon2id (default settings: 19 MiB, 2
/// passes) to make each password guess slow. Changing any of these makes
/// existing accounts unusable.
pub struct Suite;

impl CipherSuite for Suite {
    type OprfCs = opaque_ke::Ristretto255;
    type KeyExchange = opaque_ke::TripleDh<opaque_ke::Ristretto255, sha2::Sha512>;
    type Ksf = opaque_ke::argon2::Argon2<'static>;
}

/// Checked in the browser, since the server never sees the password.
pub const MIN_PASSWORD_CHARS: usize = 10;

const DAMAGED: &str = "Something went wrong with the sign-in data. Reload the page and try again.";
const WRONG: &str = "That username and password don't match.";

// ======================================================================
// Types shared by server and browser
// ======================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignInState {
    /// No account exists yet.
    pub needs_setup: bool,
    /// Who is signed in, if anyone.
    pub username: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoginChallenge {
    pub id: String,
    pub response: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub label: String,
    pub created_ms: i64,
    pub last_used_ms: i64,
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemberInfo {
    pub id: i64,
    pub username: String,
    pub admin: bool,
    /// The signed-in user.
    pub you: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InviteInfo {
    pub id: i64,
    pub created_ms: i64,
    pub expires_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountOverview {
    pub username: String,
    /// The password was confirmed in the last few minutes.
    pub elevated: bool,
    pub devices: Vec<DeviceInfo>,
    /// Can invite and remove people. `members` and `invites` are empty
    /// for everyone else.
    pub admin: bool,
    pub members: Vec<MemberInfo>,
    pub invites: Vec<InviteInfo>,
}

// ======================================================================
// Server functions: signing in (no session needed)
// ======================================================================

#[cfg(feature = "ssr")]
fn fail(e: crate::accounts::AuthError) -> ServerFnError {
    ServerFnError::new(e.0)
}

#[server(prefix = "/api/auth", endpoint = "status")]
pub async fn auth_status() -> Result<SignInState, ServerFnError> {
    let state = crate::server::state().await?;
    let username = crate::accounts::current_user().await.ok().map(|u| u.username);
    Ok(SignInState { needs_setup: state.accounts.needs_setup(), username })
}

#[server(prefix = "/api/auth", endpoint = "setup_start", input = Json)]
pub async fn setup_start(username: String, request: Vec<u8>) -> Result<Vec<u8>, ServerFnError> {
    crate::server::state().await?.accounts.setup_start(&username, &request).map_err(fail)
}

/// Creates the first account, signs in and returns the recovery key text.
#[server(prefix = "/api/auth", endpoint = "setup_finish", input = Json)]
pub async fn setup_finish(username: String, upload: Vec<u8>, unlock: Vec<u8>, remember: bool) -> Result<String, ServerFnError> {
    use crate::accounts::{is_secure, request, set_cookies, user_agent};
    let state = crate::server::state().await?;
    let req = request().await?;
    let (id, username, key, recovery) = state.accounts.setup_finish(&state.db, &username, &upload, &unlock).await.map_err(fail)?;
    let jar = state.accounts.sign_in(&state.db, id, username, key, remember, &user_agent(&req), is_secure(&req)).await.map_err(fail)?;
    set_cookies(&jar);
    Ok(recovery)
}

#[server(prefix = "/api/auth", endpoint = "join_start", input = Json)]
pub async fn join_start(code: String, username: String, request: Vec<u8>) -> Result<Vec<u8>, ServerFnError> {
    let state = crate::server::state().await?;
    state.accounts.join_start(&state.db, &code, &username, &request).await.map_err(fail)
}

/// Creates an account with an invite, signs in and returns the recovery key
/// text.
#[server(prefix = "/api/auth", endpoint = "join_finish", input = Json)]
pub async fn join_finish(code: String, username: String, upload: Vec<u8>, unlock: Vec<u8>, remember: bool) -> Result<String, ServerFnError> {
    use crate::accounts::{is_secure, request, set_cookies, user_agent};
    let state = crate::server::state().await?;
    let req = request().await?;
    let (id, username, key, recovery) = state.accounts.join_finish(&state.db, &code, &username, &upload, &unlock).await.map_err(fail)?;
    let jar = state.accounts.sign_in(&state.db, id, username, key, remember, &user_agent(&req), is_secure(&req)).await.map_err(fail)?;
    set_cookies(&jar);
    Ok(recovery)
}

#[server(prefix = "/api/auth", endpoint = "login_start", input = Json)]
pub async fn login_start(username: String, request: Vec<u8>) -> Result<LoginChallenge, ServerFnError> {
    let state = crate::server::state().await?;
    let (id, response) = state.accounts.login_start(&state.db, &username, &request).await.map_err(fail)?;
    Ok(LoginChallenge { id, response })
}

#[server(prefix = "/api/auth", endpoint = "login_finish", input = Json)]
pub async fn login_finish(login_id: String, finalization: Vec<u8>, unlock: Vec<u8>, remember: bool) -> Result<(), ServerFnError> {
    use crate::accounts::{is_secure, request, set_cookies, user_agent};
    let state = crate::server::state().await?;
    let req = request().await?;
    let (row, key) = state.accounts.login_finish(&state.db, &login_id, &finalization, &unlock).await.map_err(fail)?;
    let jar = state.accounts.sign_in(&state.db, row.id, row.username, key, remember, &user_agent(&req), is_secure(&req)).await.map_err(fail)?;
    set_cookies(&jar);
    Ok(())
}

#[server(prefix = "/api/auth", endpoint = "recover_start", input = Json)]
pub async fn recover_start(username: String, recovery_key: String, request: Vec<u8>) -> Result<Vec<u8>, ServerFnError> {
    let state = crate::server::state().await?;
    state.accounts.recover_start(&state.db, &username, &recovery_key, &request).await.map_err(fail)
}

/// Sets a new password with the recovery key, signs in, and returns the
/// replacement recovery key.
#[server(prefix = "/api/auth", endpoint = "recover_finish", input = Json)]
pub async fn recover_finish(
    username: String,
    recovery_key: String,
    upload: Vec<u8>,
    unlock: Vec<u8>,
    remember: bool,
) -> Result<String, ServerFnError> {
    use crate::accounts::{is_secure, request, set_cookies, user_agent};
    let state = crate::server::state().await?;
    let req = request().await?;
    let (row, key, recovery) =
        state.accounts.recover_finish(&state.db, &username, &recovery_key, &upload, &unlock).await.map_err(fail)?;
    let jar = state.accounts.sign_in(&state.db, row.id, row.username, key, remember, &user_agent(&req), is_secure(&req)).await.map_err(fail)?;
    set_cookies(&jar);
    Ok(recovery)
}

/// Ends this session and forgets this device.
#[server(prefix = "/api/auth", endpoint = "lock")]
pub async fn lock() -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let req = crate::accounts::request().await?;
    let jar = state.accounts.sign_out(&state.db, &req).await;
    crate::accounts::set_cookies(&jar);
    Ok(())
}

// ======================================================================
// Server functions: the Account page (session needed)
// ======================================================================

#[server(prefix = "/api/account", endpoint = "info")]
pub async fn account_info() -> Result<AccountOverview, ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    let current = crate::accounts::Accounts::current_device(&user).map(str::to_string);
    let devices = state
        .db
        .devices(user.id)
        .await
        .map_err(ServerFnError::new)?
        .into_iter()
        .map(|d| DeviceInfo {
            current: current.as_deref() == Some(d.id.as_str()),
            id: d.id,
            label: d.label,
            created_ms: d.created_ms,
            last_used_ms: d.last_used_ms,
        })
        .collect();
    let admin = state.accounts.is_admin(&state.db, &user).await.map_err(fail)?;
    let (members, invites) = if admin {
        let members = state.db.members().await.map_err(ServerFnError::new)?;
        let invites = state.db.invites().await.map_err(ServerFnError::new)?;
        (
            members
                .into_iter()
                .map(|m| MemberInfo { you: m.id == user.id, id: m.id, username: m.username, admin: m.admin })
                .collect(),
            invites.into_iter().map(|i| InviteInfo { id: i.id, created_ms: i.created_ms, expires_ms: i.expires_ms }).collect(),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(AccountOverview { elevated: state.accounts.is_elevated(&user), username: user.username, devices, admin, members, invites })
}

/// Makes a one-time invite (admin only) and returns its code.
#[server(prefix = "/api/account", endpoint = "invite")]
pub async fn create_invite() -> Result<String, ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.create_invite(&state.db, &user).await.map_err(fail)
}

#[server(prefix = "/api/account", endpoint = "revoke_invite")]
pub async fn revoke_invite(id: i64) -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.revoke_invite(&state.db, &user, id).await.map_err(fail)
}

/// Deletes another account and everything in it (admin only).
#[server(prefix = "/api/account", endpoint = "remove_member")]
pub async fn remove_member(id: i64) -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.remove_member(&state.db, &user, id).await.map_err(fail)
}

/// Re-enters the password (start with [`login_start`]) to allow sensitive
/// changes for a few minutes.
#[server(prefix = "/api/account", endpoint = "confirm", input = Json)]
pub async fn confirm_password(login_id: String, finalization: Vec<u8>, unlock: Vec<u8>) -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.reauthenticate(&state.db, &user, &login_id, &finalization, &unlock).await.map_err(fail)
}

#[server(prefix = "/api/account", endpoint = "password_start", input = Json)]
pub async fn change_password_start(request: Vec<u8>) -> Result<Vec<u8>, ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.change_password_start(&user, &request).map_err(fail)
}

#[server(prefix = "/api/account", endpoint = "password_finish", input = Json)]
pub async fn change_password_finish(upload: Vec<u8>, unlock: Vec<u8>, messages: Option<WrappedKey>) -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    let req = crate::accounts::request().await?;
    // The same messages key, wrapped for the new password.
    let current = state.db.message_key(user.id).await.map_err(ServerFnError::new)?.map(|k| k.id);
    if current != messages.as_ref().map(|k| k.id.clone()) {
        return Err(ServerFnError::new("Messages changed in another browser just now. Reload the page and try again."));
    }
    state.accounts.change_password_finish(&state.db, &user, &upload, &unlock).await.map_err(fail)?;
    if let Some(key) = messages {
        state.db.set_message_key(user.id, key, current).await.map_err(ServerFnError::new)?;
    }
    // Remembered devices were all forgotten, this one included.
    crate::accounts::set_cookies(&crate::accounts::CookieJar::forget_device(crate::accounts::is_secure(&req)));
    Ok(())
}

#[server(prefix = "/api/account", endpoint = "recovery")]
pub async fn replace_recovery_key() -> Result<String, ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.new_recovery_key(&state.db, &user).await.map_err(fail)
}

#[server(prefix = "/api/account", endpoint = "forget_device")]
pub async fn forget_device(id: String) -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.forget_device(&state.db, &user, &id).await.map_err(fail)
}

#[server(prefix = "/api/account", endpoint = "sign_out_others")]
pub async fn sign_out_others() -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    state.accounts.sign_out_others(&state.db, &user).await.map_err(fail)
}

// ======================================================================
// OPAQUE in the browser
// ======================================================================

/// The key sent to the server to unlock the user's data. A second key
/// derived from the same export key (`e2ee::password_key`) protects
/// end-to-end encrypted messages; that one never leaves the browser.
fn unlock_key(export_key: &[u8]) -> Vec<u8> {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<sha2::Sha512>::new(None, export_key)
        .expand(b"terrarium v1 server unlock", &mut out)
        .expect("32 bytes is a valid HKDF length");
    out.to_vec()
}

#[cfg(test)]
pub(crate) fn tests_unlock_key(export_key: &[u8]) -> Vec<u8> {
    unlock_key(export_key)
}

/// Registers `password`. `respond` sends the first message to the server
/// and returns its answer. Returns (upload, unlock key, the
/// browser's own key for messages).
async fn opaque_register<Fut>(password: &str, respond: impl FnOnce(Vec<u8>) -> Fut) -> Result<(Vec<u8>, Vec<u8>, Key), String>
where
    Fut: std::future::Future<Output = Result<Vec<u8>, ServerFnError>>,
{
    let start = ClientRegistration::<Suite>::start(&mut OsRng, password.as_bytes()).map_err(|_| DAMAGED.to_string())?;
    let response = respond(start.message.serialize().to_vec()).await.map_err(error_text)?;
    let response = RegistrationResponse::<Suite>::deserialize(&response).map_err(|_| DAMAGED.to_string())?;
    let finish = start
        .state
        .finish(&mut OsRng, password.as_bytes(), response, ClientRegistrationFinishParameters::default())
        .map_err(|_| DAMAGED.to_string())?;
    Ok((finish.message.serialize().to_vec(), unlock_key(&finish.export_key), password_key(&finish.export_key)))
}

/// Runs a login up to its last message. Returns (login id, finalization,
/// unlock key, the browser's own key for messages). A wrong password is detected here, in the browser.
pub(crate) async fn opaque_login(username: &str, password: &str) -> Result<(String, Vec<u8>, Vec<u8>, Key), String> {
    let start = ClientLogin::<Suite>::start(&mut OsRng, password.as_bytes()).map_err(|_| DAMAGED.to_string())?;
    let challenge = login_start(username.trim().to_string(), start.message.serialize().to_vec()).await.map_err(error_text)?;
    let response = CredentialResponse::<Suite>::deserialize(&challenge.response).map_err(|_| DAMAGED.to_string())?;
    let finish = start
        .state
        .finish(&mut OsRng, password.as_bytes(), response, ClientLoginFinishParameters::default())
        .map_err(|_| WRONG.to_string())?;
    Ok((challenge.id, finish.message.serialize().to_vec(), unlock_key(&finish.export_key), password_key(&finish.export_key)))
}

fn check_new_password(password: &str, confirm: &str) -> Result<(), String> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(format!("Use at least {MIN_PASSWORD_CHARS} characters for your password."));
    }
    if password != confirm {
        return Err("The two passwords don't match.".into());
    }
    Ok(())
}

/// Only paths on this site, so a link can't send you elsewhere after
/// signing in.
fn safe_next(next: Option<String>) -> String {
    match next {
        Some(n) if n.starts_with('/') && !n.starts_with("//") && !n.starts_with("/\\") => n,
        _ => "/".into(),
    }
}

/// Full page load, so the server renders the next page with the session.
fn go(path: &str) {
    let _ = window().location().replace(path);
}

// ======================================================================
// Pages
// ======================================================================

#[component]
fn AuthCard(title: &'static str, children: Children) -> impl IntoView {
    view! {
        <crate::desktop::DialogWindow>
            <section class="pane auth-pane">
                <div class="auth-scroll">
                    <div class="auth-card">
                        <span class="auth-logo" aria-hidden="true"></span>
                        <h1>{title}</h1>
                        {children()}
                    </div>
                </div>
            </section>
        </crate::desktop::DialogWindow>
    }
}

#[component]
pub(crate) fn FormError(error: RwSignal<Option<String>>) -> impl IntoView {
    view! { <p class="auth-error" role="alert" hidden=move || error.with(Option::is_none)>{move || error.get()}</p> }
}

#[component]
pub(crate) fn TextField(
    label: &'static str,
    value: RwSignal<String>,
    #[prop(default = "text")] kind: &'static str,
    #[prop(optional)] autocomplete: &'static str,
    #[prop(optional)] name: &'static str,
) -> impl IntoView {
    view! {
        <label class="auth-field">
            <span>{label}</span>
            <input
                type=kind
                name=name
                autocomplete=autocomplete
                autocapitalize="none"
                spellcheck="false"
                prop:value=move || value.get()
                on:input=move |ev| value.set(event_target_value(&ev))
            />
        </label>
    }
}

#[component]
fn RememberBox(value: RwSignal<bool>) -> impl IntoView {
    view! {
        <label class="auth-check">
            <input type="checkbox" prop:checked=move || value.get() on:change=move |ev| value.set(event_target_checked(&ev)) />
            <span>"Keep me signed in on this device for 30 days"</span>
        </label>
    }
}

/// Shows a recovery key once, with a copy button, until the user says it
/// is saved.
#[component]
fn RecoveryKey(key: String, #[prop(into)] on_done: Callback<()>, done_label: &'static str) -> impl IntoView {
    let saved = RwSignal::new(false);
    let copied = RwSignal::new(false);
    let text = key.clone();
    let copy = move |_| {
        let text = text.clone();
        spawn_local(async move {
            if crate::chat::copy_to_clipboard(&text).await {
                copied.set(true);
            }
        });
    };
    view! {
        <div class="recovery">
            <p>
                "This is your recovery key. If you forget your password, it's the only way back into your notes, \
                 calendar and chats: nobody can reset the password for you, not even whoever runs this server."
            </p>
            <code class="recovery-key">{key}</code>
            <button class="aero-btn" type="button" on:click=copy>{move || if copied.get() { "Copied" } else { "Copy" }}</button>
            <p class="auth-note">
                "Keep it somewhere safe away from this computer, such as a password manager or on paper. \
                 It won't be shown again."
            </p>
            <label class="auth-check">
                <input type="checkbox" on:change=move |ev| saved.set(event_target_checked(&ev)) />
                <span>"I've saved my recovery key"</span>
            </label>
            <button class="aero-btn auth-submit" type="button" disabled=move || !saved.get() on:click=move |_| on_done.run(())>
                {done_label}
            </button>
        </div>
    }
}

#[component]
pub fn LoginPage() -> impl IntoView {
    let query = use_query_map();
    let status = Resource::new(|| (), |_| auth_status());
    let (username, password) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let remember = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    // The session is over, however it ended.
    Effect::new(move |_| messenger::forget_keys());

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let (name, pw, keep) = (username.get_untracked(), password.get_untracked(), remember.get_untracked());
        if name.trim().is_empty() || pw.is_empty() {
            error.set(Some("Enter your username and password.".into()));
            return;
        }
        let next = safe_next(query.with_untracked(|q| q.get("next")));
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = async {
                let (id, finalization, unlock, messages) = opaque_login(&name, &pw).await?;
                login_finish(id, finalization, unlock, keep).await.map_err(error_text)?;
                // If this fails, Messages asks for the password itself.
                let _ = messenger::unlock(&messages).await;
                Ok::<_, String>(())
            }
            .await;
            match result {
                Ok(()) => go(&next),
                Err(e) => {
                    busy.set(false);
                    error.set(Some(e));
                }
            }
        });
    };

    view! {
        <Title text="Sign in · Terrarium" />
        <AuthCard title="Sign in">
            <Suspense fallback=|| ()>
                {move || {
                    status.get().and_then(Result::ok).filter(|s| s.needs_setup).map(|_| {
                        view! {
                            <p class="auth-note">"Terrarium isn't set up yet. " <a href="/setup">"Create your account"</a></p>
                        }
                    })
                }}
            </Suspense>
            <form class="auth-form" on:submit=submit>
                <TextField label="Username" value=username name="username" autocomplete="username" />
                <TextField label="Password" value=password kind="password" name="password" autocomplete="current-password" />
                <RememberBox value=remember />
                <FormError error />
                <button class="aero-btn auth-submit" type="submit" disabled=move || busy.get()>
                    {move || if busy.get() { "Signing in…" } else { "Sign in" }}
                </button>
            </form>
            <p class="auth-foot"><a href="/recover">"Forgot your password? Use your recovery key"</a></p>
            <p class="auth-foot"><a href="/join">"Got an invite? Create your account"</a></p>
        </AuthCard>
    }
}

#[component]
pub fn SetupPage() -> impl IntoView {
    let status = Resource::new(|| (), |_| auth_status());
    let (username, password, confirm) = (RwSignal::new(String::new()), RwSignal::new(String::new()), RwSignal::new(String::new()));
    let remember = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let recovery = RwSignal::new(None::<String>);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let (name, pw, again, keep) = (username.get_untracked(), password.get_untracked(), confirm.get_untracked(), remember.get_untracked());
        if name.trim().is_empty() {
            error.set(Some("Choose a username.".into()));
            return;
        }
        if let Err(e) = check_new_password(&pw, &again) {
            error.set(Some(e));
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = async {
                let name = name.trim().to_string();
                let (upload, unlock, messages) = opaque_register(&pw, |request| setup_start(name.clone(), request)).await?;
                let key = setup_finish(name, upload, unlock, keep).await.map_err(error_text)?;
                let _ = messenger::unlock(&messages).await;
                Ok::<_, String>(key)
            }
            .await;
            busy.set(false);
            match result {
                Ok(key) => recovery.set(Some(key)),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    view! {
        <Title text="Set up · Terrarium" />
        <AuthCard title="Welcome to Terrarium">
            {move || match recovery.get() {
                Some(key) => view! { <RecoveryKey key on_done=move |_| go("/") done_label="Open Terrarium" /> }.into_any(),
                None => view! {
                    <Suspense fallback=|| ()>
                        {move || {
                            status.get().and_then(Result::ok).filter(|s| !s.needs_setup).map(|_| {
                                view! { <p class="auth-note">"Terrarium is already set up. " <a href="/login">"Sign in"</a></p> }
                            })
                        }}
                    </Suspense>
                    <p class="auth-intro">
                        "Create your account. Your notes, calendar, chats and calculations will be encrypted with a key \
                         that only your password or your recovery key can unlock. Anything already saved here moves \
                         into this account."
                    </p>
                    <form class="auth-form" on:submit=submit>
                        <TextField label="Username" value=username name="username" autocomplete="username" />
                        <TextField label="Password" value=password kind="password" name="new-password" autocomplete="new-password" />
                        <TextField label="Password again" value=confirm kind="password" name="confirm-password" autocomplete="new-password" />
                        <RememberBox value=remember />
                        <FormError error />
                        <button class="aero-btn auth-submit" type="submit" disabled=move || busy.get()>
                            {move || if busy.get() { "Creating your account…" } else { "Create account" }}
                        </button>
                    </form>
                }
                .into_any(),
            }}
        </AuthCard>
    }
}

/// Creating an account with an invite from the admin. The invite link
/// carries the code as `?code=…`.
#[component]
pub fn JoinPage() -> impl IntoView {
    let query = use_query_map();
    let code = RwSignal::new(query.with_untracked(|q| q.get("code")).unwrap_or_default());
    let from_link = !code.get_untracked().trim().is_empty();
    let (username, password, confirm) = (RwSignal::new(String::new()), RwSignal::new(String::new()), RwSignal::new(String::new()));
    let remember = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let recovery = RwSignal::new(None::<String>);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let (invite, name, pw, again, keep) =
            (code.get_untracked(), username.get_untracked(), password.get_untracked(), confirm.get_untracked(), remember.get_untracked());
        if invite.trim().is_empty() {
            error.set(Some("Enter the invite code you were given.".into()));
            return;
        }
        if name.trim().is_empty() {
            error.set(Some("Choose a username.".into()));
            return;
        }
        if let Err(e) = check_new_password(&pw, &again) {
            error.set(Some(e));
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = async {
                let (invite, name) = (invite.trim().to_string(), name.trim().to_string());
                let (upload, unlock, messages) =
                    opaque_register(&pw, |request| join_start(invite.clone(), name.clone(), request)).await?;
                let key = join_finish(invite, name, upload, unlock, keep).await.map_err(error_text)?;
                let _ = messenger::unlock(&messages).await;
                Ok::<_, String>(key)
            }
            .await;
            busy.set(false);
            match result {
                Ok(key) => recovery.set(Some(key)),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    view! {
        <Title text="Join · Terrarium" />
        <AuthCard title="Join Terrarium">
            {move || match recovery.get() {
                Some(key) => view! { <RecoveryKey key on_done=move |_| go("/") done_label="Open Terrarium" /> }.into_any(),
                None => view! {
                    <p class="auth-intro">
                        "Create your own account. Your notes, calendar, chats and calculations are encrypted with a key \
                         that only your password or your recovery key can unlock, so nobody else here can read them."
                    </p>
                    <form class="auth-form" on:submit=submit>
                        {(!from_link).then(|| view! { <TextField label="Invite code" value=code name="invite-code" autocomplete="off" /> })}
                        <TextField label="Username" value=username name="username" autocomplete="username" />
                        <TextField label="Password" value=password kind="password" name="new-password" autocomplete="new-password" />
                        <TextField label="Password again" value=confirm kind="password" name="confirm-password" autocomplete="new-password" />
                        <RememberBox value=remember />
                        <FormError error />
                        <button class="aero-btn auth-submit" type="submit" disabled=move || busy.get()>
                            {move || if busy.get() { "Creating your account…" } else { "Create account" }}
                        </button>
                    </form>
                    <p class="auth-foot"><a href="/login">"Already have an account? Sign in"</a></p>
                }
                .into_any(),
            }}
        </AuthCard>
    }
}

#[component]
pub fn RecoverPage() -> impl IntoView {
    let (username, key) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let (password, confirm) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let remember = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let recovery = RwSignal::new(None::<String>);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let (name, code, pw, again, keep) =
            (username.get_untracked(), key.get_untracked(), password.get_untracked(), confirm.get_untracked(), remember.get_untracked());
        if name.trim().is_empty() || code.trim().is_empty() {
            error.set(Some("Enter your username and recovery key.".into()));
            return;
        }
        if let Err(e) = check_new_password(&pw, &again) {
            error.set(Some(e));
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = async {
                let name = name.trim().to_string();
                let (upload, unlock, messages) =
                    opaque_register(&pw, |request| recover_start(name.clone(), code.clone(), request)).await?;
                let key = recover_finish(name, code, upload, unlock, keep).await.map_err(error_text)?;
                // Only the old password could open the old messages key.
                let _ = messenger::start_over(&messages).await;
                Ok::<_, String>(key)
            }
            .await;
            busy.set(false);
            match result {
                Ok(new_key) => recovery.set(Some(new_key)),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    view! {
        <Title text="Recover your account · Terrarium" />
        <AuthCard title="Use your recovery key">
            {move || match recovery.get() {
                Some(new_key) => view! {
                    <p class="auth-success">"Your password is changed. Your old recovery key no longer works; here is a new one."</p>
                    <RecoveryKey key=new_key on_done=move |_| go("/") done_label="Open Terrarium" />
                }
                .into_any(),
                None => view! {
                    <p class="auth-intro">
                        "Set a new password with the recovery key you saved when you created your account. \
                         Every device will be signed out."
                    </p>
                    <p class="auth-note">
                        "Your notes, calendar and chats with the assistant come back. Your history in Messages doesn't: \
                         only your old password could open it, so it's deleted and Messages starts over."
                    </p>
                    <form class="auth-form" on:submit=submit>
                        <TextField label="Username" value=username name="username" autocomplete="username" />
                        <TextField label="Recovery key" value=key name="recovery-key" autocomplete="off" />
                        <TextField label="New password" value=password kind="password" name="new-password" autocomplete="new-password" />
                        <TextField label="New password again" value=confirm kind="password" name="confirm-password" autocomplete="new-password" />
                        <RememberBox value=remember />
                        <FormError error />
                        <button class="aero-btn auth-submit" type="submit" disabled=move || busy.get()>
                            {move || if busy.get() { "Setting your password…" } else { "Set new password" }}
                        </button>
                    </form>
                    <p class="auth-foot"><a href="/login">"Back to sign in"</a></p>
                }
                .into_any(),
            }}
        </AuthCard>
    }
}

/// Signs out of this device and goes to the login page.
pub fn lock_now() {
    spawn_local(async move {
        messenger::forget_keys();
        let _ = lock().await;
        go("/login");
    });
}

#[component]
pub fn AccountPage() -> impl IntoView {
    let info = Resource::new(|| (), |_| account_info());
    let refresh = Callback::new(move |_| info.refetch());
    // Kept here so messages survive the details redrawing after a change.
    let messages = Messages { error: RwSignal::new(None), notice: RwSignal::new(None), invite: RwSignal::new(None) };

    view! {
        <section class="pane">
            <div class="toolbar">
                <span class="toolbar-title">"Account"</span>
                <span class="spacer"></span>
                <button class="aero-btn" on:click=move |_| lock_now() title="Sign out on this device; your password is needed next time">
                    "Lock"
                </button>
            </div>
            <div class="account-scroll">
                <div class="account-wrap">
                    <Suspense fallback=|| view! { <p class="auth-note">"Loading…"</p> }>
                        {move || info.get().map(|result| match result {
                            Err(e) => view! { <p class="auth-error">{error_text(e)}</p> }.into_any(),
                            Ok(info) => view! { <AccountDetails info refresh messages /> }.into_any(),
                        })}
                    </Suspense>
                </div>
            </div>
        </section>
    }
}

#[derive(Clone, Copy)]
struct Messages {
    error: RwSignal<Option<String>>,
    notice: RwSignal<Option<String>>,
    /// The invite code just made, shown once.
    invite: RwSignal<Option<String>>,
}

#[component]
fn AccountDetails(info: AccountOverview, refresh: Callback<()>, messages: Messages) -> impl IntoView {
    let AccountOverview { username, elevated, devices, admin, members, invites } = info;
    let mounted = RwSignal::new(false);
    Effect::new(move |_| mounted.set(true));
    let Messages { error, notice, invite } = messages;
    let busy = RwSignal::new(false);

    // Runs a sensitive action; if the confirmation has expired, the page
    // goes back to asking for the password.
    let act = move |action: std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>>>>| {
        busy.set(true);
        error.set(None);
        notice.set(None);
        spawn_local(async move {
            let result = action.await;
            busy.set(false);
            match result {
                Ok(message) => {
                    notice.set(Some(message));
                    refresh.run(());
                }
                Err(e) => {
                    if e.contains("password again") {
                        refresh.run(());
                    }
                    error.set(Some(e));
                }
            }
        });
    };

    let confirm_pw = RwSignal::new(String::new());
    let name = username.clone();
    let confirm = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let (name, pw) = (name.clone(), confirm_pw.get_untracked());
        if pw.is_empty() {
            error.set(Some("Enter your password.".into()));
            return;
        }
        confirm_pw.set(String::new());
        act(Box::pin(async move {
            let (id, finalization, unlock, messages) = opaque_login(&name, &pw).await?;
            let _ = messenger::unlock(&messages).await;
            confirm_password(id, finalization, unlock).await.map_err(error_text)?;
            Ok("Confirmed. You can change these settings for the next 5 minutes.".into())
        }));
    };

    let (new_pw, new_again) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let change = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let (pw, again) = (new_pw.get_untracked(), new_again.get_untracked());
        if let Err(e) = check_new_password(&pw, &again) {
            error.set(Some(e));
            return;
        }
        new_pw.set(String::new());
        new_again.set(String::new());
        act(Box::pin(async move {
            let (upload, unlock, messages) = opaque_register(&pw, change_password_start).await?;
            let messages = messenger::rewrap(&messages).await?;
            change_password_finish(upload, unlock, messages).await.map_err(error_text)?;
            Ok("Password changed. Other devices were signed out.".into())
        }));
    };

    let new_key = RwSignal::new(None::<String>);
    let replace_key = move |_| {
        busy.set(true);
        error.set(None);
        notice.set(None);
        spawn_local(async move {
            let result = replace_recovery_key().await.map_err(error_text);
            busy.set(false);
            match result {
                Ok(key) => new_key.set(Some(key)),
                Err(e) => {
                    refresh.run(());
                    error.set(Some(e));
                }
            }
        });
    };

    let others = devices.iter().any(|d| !d.current);
    view! {
        <p class="account-who">"Signed in as " <b>{username.clone()}</b></p>
        <p class="auth-success" hidden=move || notice.with(Option::is_none)>{move || notice.get()}</p>
        <FormError error />

        <crate::models::ModelSection />

        <h2>"Security"</h2>
        {if elevated {
            view! {
                <h3>"Change password"</h3>
                <form class="auth-form account-form" on:submit=change>
                    <input type="text" name="username" autocomplete="username" prop:value=username.clone() hidden />
                    <TextField label="New password" value=new_pw kind="password" name="new-password" autocomplete="new-password" />
                    <TextField label="New password again" value=new_again kind="password" name="confirm-password" autocomplete="new-password" />
                    <button class="aero-btn" type="submit" disabled=move || busy.get()>"Change password"</button>
                </form>
                <p class="auth-note">"Every remembered device, including this one, will need the new password."</p>

                <h3>"Recovery key"</h3>
                {move || match new_key.get() {
                    Some(key) => view! {
                        <RecoveryKey key on_done=move |_| new_key.set(None) done_label="Done" />
                    }
                    .into_any(),
                    None => view! {
                        <p class="auth-note">"Lost your recovery key, or think someone has seen it? Make a new one; the old one stops working."</p>
                        <button class="aero-btn" disabled=move || busy.get() on:click=replace_key>"Make a new recovery key"</button>
                    }
                    .into_any(),
                }}
            }
            .into_any()
        } else {
            view! {
                <p class="auth-note">
                    {if admin {
                        "To change your password, recovery key or devices, or to invite or remove people, enter your password again."
                    } else {
                        "To change your password, recovery key or devices, enter your password again."
                    }}
                </p>
                <form class="auth-form account-form" on:submit=confirm>
                    <input type="text" name="username" autocomplete="username" prop:value=username.clone() hidden />
                    <TextField label="Password" value=confirm_pw kind="password" name="password" autocomplete="current-password" />
                    <button class="aero-btn" type="submit" disabled=move || busy.get()>
                        {move || if busy.get() { "Checking…" } else { "Confirm" }}
                    </button>
                </form>
            }
            .into_any()
        }}

        <h2>"Remembered devices"</h2>
        {if devices.is_empty() {
            view! { <p class="auth-note">"No devices are remembered. Tick “Keep me signed in” when you sign in to skip the password for 30 days."</p> }.into_any()
        } else {
            view! {
                <ul class="device-list">
                    {devices
                        .into_iter()
                        .map(|d| {
                            let id = d.id.clone();
                            let forget = move |_| {
                                let id = id.clone();
                                act(Box::pin(async move {
                                    forget_device(id).await.map_err(error_text)?;
                                    Ok("Device forgotten.".into())
                                }));
                            };
                            let last_used = d.last_used_ms as u64;
                            view! {
                                <li class="device">
                                    <span class="device-name">
                                        {d.label}
                                        {d.current.then(|| view! { <span class="device-tag">"This device"</span> })}
                                    </span>
                                    <span class="device-time">{move || mounted.get().then(|| format!("Last used {}", format_time(last_used)))}</span>
                                    <button class="aero-btn small" disabled=move || busy.get() || !elevated on:click=forget>"Forget"</button>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
            }
            .into_any()
        }}
        <button
            class="aero-btn"
            disabled=move || busy.get() || !elevated
            hidden=!others && !elevated
            on:click=move |_| act(Box::pin(async move {
                sign_out_others().await.map_err(error_text)?;
                Ok("Every other session and device was signed out.".into())
            }))
        >
            "Sign out everywhere else"
        </button>

        <crate::messages::MessagesSection admin />

        {admin.then(|| view! { <People members invites elevated busy mounted invite act /> })}
    }
}

/// The admin's list of accounts and invites.
#[component]
fn People<A>(
    members: Vec<MemberInfo>,
    invites: Vec<InviteInfo>,
    elevated: bool,
    busy: RwSignal<bool>,
    mounted: RwSignal<bool>,
    invite: RwSignal<Option<String>>,
    act: A,
) -> impl IntoView
where
    A: Fn(std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>>>>) + Copy + Send + Sync + 'static,
{
    let copied = RwSignal::new(false);
    let make_invite = move |_| {
        copied.set(false);
        act(Box::pin(async move {
            let code = create_invite().await.map_err(error_text)?;
            invite.set(Some(code));
            Ok("Invite made. Send the link to the person you're inviting.".into())
        }));
    };
    let link = move || {
        invite.get().map(|code| {
            let origin = window().location().origin().unwrap_or_default();
            format!("{origin}/join?code={code}")
        })
    };
    let copy = move |_| {
        let Some(text) = link() else { return };
        spawn_local(async move {
            if crate::chat::copy_to_clipboard(&text).await {
                copied.set(true);
            }
        });
    };

    view! {
        <h2>"People"</h2>
        <p class="auth-note">
            "Everyone has their own notes, calendar, chats and news, encrypted with their own password. \
             You can't read theirs, and they can't read yours."
        </p>
        <ul class="device-list">
            {members
                .into_iter()
                .map(|m| {
                    let (id, name) = (m.id, m.username.clone());
                    let remove = move |_| {
                        let question = format!(
                            "Remove {name}'s account? Their notes, calendar, chats and news are deleted for good."
                        );
                        if !window().confirm_with_message(&question).unwrap_or(false) {
                            return;
                        }
                        act(Box::pin(async move {
                            remove_member(id).await.map_err(error_text)?;
                            Ok("Account removed.".into())
                        }));
                    };
                    view! {
                        <li class="device">
                            <span class="device-name">
                                {m.username}
                                {m.you.then(|| view! { <span class="device-tag">"You"</span> })}
                                {m.admin.then(|| view! { <span class="device-tag">"Admin"</span> })}
                            </span>
                            {(!m.admin).then(|| view! {
                                <button class="aero-btn small" disabled=move || busy.get() || !elevated on:click=remove>"Remove"</button>
                            })}
                        </li>
                    }
                })
                .collect_view()}
        </ul>

        <h3>"Invites"</h3>
        {move || match link() {
            Some(url) => view! {
                <div class="recovery">
                    <p class="auth-note">
                        "Send this link to the person you're inviting. It works once, for 7 days, \
                         and won't be shown again. They need to open it while signed out, for example on their own device."
                    </p>
                    <code class="recovery-key">{url}</code>
                    <button class="aero-btn" type="button" on:click=copy>{move || if copied.get() { "Copied" } else { "Copy link" }}</button>
                    <button class="aero-btn" type="button" on:click=move |_| invite.set(None)>"Done"</button>
                </div>
            }
            .into_any(),
            None => view! {
                <p class="auth-note">"An invite is a one-time link someone can use to create their own account here."</p>
                <button class="aero-btn" disabled=move || busy.get() || !elevated on:click=make_invite>"Invite someone"</button>
            }
            .into_any(),
        }}
        {(!invites.is_empty()).then(|| view! {
            <ul class="device-list invite-list">
                {invites
                    .into_iter()
                    .map(|i| {
                        let id = i.id;
                        let expires = i.expires_ms as u64;
                        let made = i.created_ms as u64;
                        let revoke = move |_| {
                            act(Box::pin(async move {
                                revoke_invite(id).await.map_err(error_text)?;
                                Ok("Invite withdrawn.".into())
                            }));
                        };
                        view! {
                            <li class="device">
                                <span class="device-name">
                                    {move || mounted.get().then(|| format!("Unused invite from {}", format_time(made)))}
                                </span>
                                <span class="device-time">{move || mounted.get().then(|| format!("Expires {}", format_time(expires)))}</span>
                                <button class="aero-btn small" disabled=move || busy.get() on:click=revoke>"Withdraw"</button>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
        })}
    }
}
