//! Which model answers in the chat. Everyone uses the server's model unless
//! they add their own cloud API key (OpenAI-compatible or Anthropic) on the
//! Account page. With a cloud model, each person chooses which tools it may
//! use, because whatever a tool reads (notes, events, articles) is sent to
//! that provider.

use crate::auth::{FormError, TextField};
use crate::chat::error_text;
use leptos::prelude::*;
use leptos::server_fn::codec::Json;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};

/// A cloud API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// Any API that speaks OpenAI's chat completions: OpenAI, OpenRouter,
    /// Groq, Mistral, DeepSeek, Together, LM Studio and more.
    #[default]
    OpenAi,
    Anthropic,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::OpenAi => "OpenAI-compatible",
            Provider::Anthropic => "Anthropic",
        }
    }
}

/// Where an OpenAI-compatible API lives when no address is given.
pub const OPENAI_URL: &str = "https://api.openai.com/v1";

/// The tools a cloud model may use. Local models can use them all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudTools {
    pub calculator: bool,
    pub web_search: bool,
    pub notes: bool,
    pub calendar: bool,
    pub news: bool,
    /// Searching chats in Messages where everyone agreed to it.
    #[serde(default)]
    pub messages: bool,
}

impl Default for CloudTools {
    /// Only tools that send nothing personal start on.
    fn default() -> Self {
        Self { calculator: true, web_search: true, notes: false, calendar: false, news: false, messages: false }
    }
}

impl CloudTools {
    /// Whether the tool called `name` may run.
    pub fn allows(&self, name: &str) -> bool {
        match name {
            "calculate" => self.calculator,
            "web_search" => self.web_search,
            "search_notes" | "read_note" | "create_note" => self.notes,
            "calendar_events" | "add_event" => self.calendar,
            "news_headlines" | "read_article" => self.news,
            "search_messages" => self.messages,
            _ => false,
        }
    }

    /// The groups that are off, for telling the model.
    pub fn off(&self) -> Vec<&'static str> {
        [
            (self.calculator, "the calculator"),
            (self.web_search, "web search"),
            (self.notes, "their notes"),
            (self.calendar, "their calendar"),
            (self.news, "their news feeds"),
            (self.messages, "their messages with other people"),
        ]
        .into_iter()
        .filter(|(on, _)| !on)
        .map(|(_, name)| name)
        .collect()
    }
}

/// The settings as the Account page sees them. The API key never comes back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelSettingsView {
    pub use_own: bool,
    pub provider: Provider,
    pub base_url: String,
    pub model: String,
    /// The end of the saved key, e.g. "…f3a9", or None if there is none.
    pub key_hint: Option<String>,
    pub tools: CloudTools,
    /// The server's model, e.g. "bonsai-2:27b".
    pub server_model: String,
    /// Who runs the server's model: "Ollama on the server" or a provider name.
    pub server_provider: String,
    /// Whether the server's model is a cloud model, so the tool choices
    /// apply to it as well.
    pub server_is_cloud: bool,
}

/// What the Account page saves.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelSettingsInput {
    pub use_own: bool,
    pub provider: Provider,
    pub base_url: String,
    pub model: String,
    /// A new key, or empty to keep the saved one.
    pub api_key: String,
    pub tools: CloudTools,
}

/// The settings as stored, sealed with the user's data key.
#[cfg(feature = "ssr")]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoredModelSettings {
    pub use_own: bool,
    pub provider: Provider,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub tools: CloudTools,
}

// ======================================================================
// Server functions
// ======================================================================

#[server(prefix = "/api/account", endpoint = "model")]
pub async fn get_model_settings() -> Result<ModelSettingsView, ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    let saved: StoredModelSettings = state.db.model_settings(user.owner()).await.map_err(ServerFnError::new)?.unwrap_or_default();
    let (server_model, server_provider, server_is_cloud) = state.server_model();
    Ok(ModelSettingsView {
        use_own: saved.use_own,
        provider: saved.provider,
        base_url: saved.base_url,
        model: saved.model,
        key_hint: (!saved.api_key.is_empty()).then(|| {
            let tail: String = saved.api_key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
            format!("…{tail}")
        }),
        tools: saved.tools,
        server_model,
        server_provider,
        server_is_cloud,
    })
}

#[server(prefix = "/api/account", endpoint = "save_model", input = Json)]
pub async fn save_model_settings(input: ModelSettingsInput) -> Result<(), ServerFnError> {
    let state = crate::server::state().await?;
    let user = crate::accounts::current_user().await?;
    let owner = user.owner();
    let saved: StoredModelSettings = state.db.model_settings(owner.clone()).await.map_err(ServerFnError::new)?.unwrap_or_default();

    let model = input.model.trim().to_string();
    let api_key = match input.api_key.trim() {
        "" if input.provider == saved.provider => saved.api_key,
        "" => String::new(),
        key => key.to_string(),
    };
    let base_url = match input.provider {
        Provider::OpenAi => input.base_url.trim().trim_end_matches('/').to_string(),
        Provider::Anthropic => String::new(),
    };
    if model.chars().count() > 200 || api_key.len() > 500 || base_url.len() > 500 {
        return Err(ServerFnError::new("One of the fields is too long."));
    }
    if input.use_own {
        if model.is_empty() {
            return Err(ServerFnError::new("Enter the model's name, e.g. gpt-5-mini or claude-opus-5-5."));
        }
        if api_key.is_empty() {
            return Err(ServerFnError::new("Enter your API key."));
        }
        if input.provider == Provider::OpenAi && !base_url.is_empty() {
            crate::providers::check_public_url(&base_url).await.map_err(ServerFnError::new)?;
        }
    }
    let settings =
        StoredModelSettings { use_own: input.use_own, provider: input.provider, base_url, model, api_key, tools: input.tools };
    state.db.set_model_settings(owner, settings).await.map_err(ServerFnError::new)
}

// ======================================================================
// Account page section
// ======================================================================

/// The "Model" section of the Account page.
#[component]
pub fn ModelSection() -> impl IntoView {
    let info = Resource::new(|| (), |_| get_model_settings());
    view! {
        <h2>"Model"</h2>
        <Suspense fallback=|| view! { <p class="auth-note">"Loading…"</p> }>
            {move || info.get().map(|result| match result {
                Err(e) => view! { <p class="auth-error">{error_text(e)}</p> }.into_any(),
                Ok(view) => view! { <ModelForm view /> }.into_any(),
            })}
        </Suspense>
    }
}

#[component]
fn ModelForm(view: ModelSettingsView) -> impl IntoView {
    let use_own = RwSignal::new(view.use_own);
    let provider = RwSignal::new(view.provider);
    let base_url = RwSignal::new(view.base_url.clone());
    let model = RwSignal::new(view.model.clone());
    let api_key = RwSignal::new(String::new());
    let key_hint = RwSignal::new(view.key_hint.clone());
    let saved_provider = RwSignal::new(view.provider);
    let tools = RwSignal::new(view.tools);
    let error = RwSignal::new(None::<String>);
    let notice = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let changes = expect_context::<crate::desktop::Changes>();

    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let input = ModelSettingsInput {
            use_own: use_own.get_untracked(),
            provider: provider.get_untracked(),
            base_url: base_url.get_untracked(),
            model: model.get_untracked(),
            api_key: api_key.get_untracked(),
            tools: tools.get_untracked(),
        };
        let new_key = input.api_key.trim().to_string();
        busy.set(true);
        error.set(None);
        notice.set(None);
        spawn_local(async move {
            let result = save_model_settings(input.clone()).await;
            busy.set(false);
            match result {
                Ok(()) => {
                    changes.model.update(|n| *n += 1);
                    if !new_key.is_empty() {
                        let tail: String = new_key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                        key_hint.set(Some(format!("…{tail}")));
                    } else if input.provider != saved_provider.get_untracked() {
                        key_hint.set(None);
                    }
                    saved_provider.set(input.provider);
                    api_key.set(String::new());
                    notice.set(Some("Saved. New messages in the chat use these settings.".into()));
                }
                Err(e) => error.set(Some(error_text(e))),
            }
        });
    };

    let server_line = format!("The server's model: {} ({}).", view.server_model, view.server_provider);
    let server_is_cloud = view.server_is_cloud;
    // Tool choices matter whenever the model in use is a cloud model.
    let cloud_in_use = move || use_own.get() || server_is_cloud;
    let key_label = move || match (key_hint.get(), provider.get() == saved_provider.get()) {
        (Some(hint), true) => format!("API key (saved, ends {hint}; leave empty to keep it)"),
        _ => "API key".to_string(),
    };

    let tool_box = move |label: &'static str, get: fn(&CloudTools) -> bool, set: fn(&mut CloudTools, bool)| {
        view! {
            <label class="auth-check">
                <input
                    type="checkbox"
                    prop:checked=move || tools.with(get)
                    on:change=move |ev| tools.update(|t| set(t, event_target_checked(&ev)))
                />
                <span>{label}</span>
            </label>
        }
    };

    view! {
        <p class="auth-success" hidden=move || notice.with(Option::is_none)>{move || notice.get()}</p>
        <FormError error />
        <p class="auth-note">{server_line}</p>
        <form class="auth-form account-form model-form" on:submit=save>
            <label class="auth-check">
                <input type="radio" name="model-source" prop:checked=move || !use_own.get() on:change=move |_| use_own.set(false) />
                <span>"Use the server's model"</span>
            </label>
            <label class="auth-check">
                <input type="radio" name="model-source" prop:checked=move || use_own.get() on:change=move |_| use_own.set(true) />
                <span>"Use my own cloud API key"</span>
            </label>

            <div class="model-own" hidden=move || !use_own.get()>
                <label class="auth-field">
                    <span>"Provider"</span>
                    <select
                        on:change=move |ev| provider.set(if event_target_value(&ev) == "anthropic" { Provider::Anthropic } else { Provider::OpenAi })
                    >
                        <option value="openai" selected=move || provider.get() == Provider::OpenAi>"OpenAI-compatible (OpenAI, OpenRouter, Groq, Mistral…)"</option>
                        <option value="anthropic" selected=move || provider.get() == Provider::Anthropic>"Anthropic (Claude)"</option>
                    </select>
                </label>
                <div hidden=move || provider.get() != Provider::OpenAi>
                    <TextField label="API address (empty for OpenAI)" value=base_url name="api-url" autocomplete="off" />
                    <p class="auth-note">"For example https://openrouter.ai/api/v1 or https://api.groq.com/openai/v1. It must be a public https address."</p>
                </div>
                <TextField label="Model" value=model name="model" autocomplete="off" />
                <p class="auth-note">
                    {move || match provider.get() {
                        Provider::OpenAi => "The model's name at that provider, e.g. gpt-5-mini, or openai/gpt-5-mini on OpenRouter. It must support tool calls.",
                        Provider::Anthropic => "e.g. claude-opus-5-5, claude-sonnet-5-5 or claude-haiku-5-5. Claude 4.6 or newer.",
                    }}
                </p>
                <label class="auth-field">
                    <span>{key_label}</span>
                    <input
                        type="password"
                        name="api-key"
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || api_key.get()
                        on:input=move |ev| api_key.set(event_target_value(&ev))
                    />
                </label>
                <p class="auth-note">"Stored encrypted with your password, like your notes. The provider bills you for what you use."</p>
            </div>

            <div class="model-tools" hidden=move || !cloud_in_use()>
                <h3>"What a cloud model may use"</h3>
                <p class="auth-note">
                    "Your messages go to the provider. Anything a tool reads, such as a note or an event, goes too. \
                     Turn on only what you're happy to share."
                </p>
                {tool_box("Calculator", |t| t.calculator, |t, v| t.calculator = v)}
                {tool_box("Web search (the search results are sent)", |t| t.web_search, |t, v| t.web_search = v)}
                {tool_box("Notes (search, read and create)", |t| t.notes, |t, v| t.notes = v)}
                {tool_box("Calendar (read and add events)", |t| t.calendar, |t, v| t.calendar = v)}
                {tool_box("News feeds and articles", |t| t.news, |t, v| t.news = v)}
                {tool_box("Messages (search chats where everyone agreed)", |t| t.messages, |t, v| t.messages = v)}
            </div>

            <button class="aero-btn" type="submit" disabled=move || busy.get()>
                {move || if busy.get() { "Saving…" } else { "Save" }}
            </button>
        </form>
    }
}
