//! The app shell: the document, the wallpaper, routing and the theme
//! picker. The desktop and its windows are in `desktop.rs`; each app
//! (Chat, Calculator, …) lives in its own file.

use crate::auth::{JoinPage, LoginPage, RecoverPage, SetupPage};
use crate::chat::Chat;
use crate::desktop::{Changes, DesktopPage, DialogWindow};
use crate::messenger::Messenger;
use crate::radio::{Radio, RadioPlayer};
use leptos::prelude::*;
use leptos_meta::{MetaTags, Stylesheet, Title, provide_meta_context};
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

/// Themes in the theme picker: (id, name, description). The id is the
/// `data-theme` value on `<html>` that style/main.css keys on; "aero" is the
/// default and has no overrides.
const THEMES: [(&str, &str, &str); 5] = [
    ("aero", "Frutiger Aero", "Sky, grass and glossy glass"),
    ("eco", "Frutiger Eco", "Leaves, dew drops and daylight"),
    ("dark-aero", "Dark Aero", "Black glass and aurora glow"),
    ("technozen", "Technozen", "Silver calm and still water"),
    ("dorfic", "DORFic", "White steel with orange accents"),
];
const THEME_KEY: &str = "theme";

/// Set to "system" to use the computer's own pointer instead of Terrarium's.
const POINTER_KEY: &str = "pointer";

/// Runs before the first paint so a saved theme never flashes the default.
/// `<html>` is outside the hydrated body, so setting it here is safe.
const THEME_BOOT: &str = "try{for(var k of ['theme','pointer']){var v=localStorage.getItem(k);\
    if(v)document.documentElement.setAttribute('data-'+k,v)}}catch(e){}";

pub fn shell(options: LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8" />
                <meta name="viewport" content="width=device-width, initial-scale=1" />
                // Sites you open, and radio stations, needn't know where from.
                <meta name="referrer" content="same-origin" />
                <link rel="icon" href="/favicon.svg" type="image/svg+xml" />
                <script inner_html=THEME_BOOT></script>
                <AutoReload options=options.clone() />
                <HydrationScripts options />
                <MetaTags />
            </head>
            <body>
                <App />
            </body>
        </html>
    }
}

/// The wallpaper, and on it the desktop or a sign-in page.
#[component]
pub fn App() -> impl IntoView {
    provide_meta_context();
    let changes = Changes::new();
    provide_context(changes);
    // App-level so a streaming reply survives closing the chat window.
    let messenger = Messenger::new();
    provide_context(messenger);
    provide_context(Chat::new(changes, messenger));
    provide_context(Radio::new());

    view! {
        <Stylesheet id="leptos" href="/pkg/terrarium.css" />
        <Title text="Terrarium" />
        <Wallpaper />
        <RadioPlayer />
        <Router>
            <Routes fallback=|| view! {
                <DialogWindow>
                    <section class="pane not-found">
                        <h2>"Page not found"</h2>
                        <a href="/">"Back to the desktop"</a>
                    </section>
                </DialogWindow>
            }>
                <Route path=path!("/") view=DesktopPage />
                // Addresses that open one app's window (see `desktop.rs`).
                <Route path=path!("/chat") view=DesktopPage />
                <Route path=path!("/messages") view=DesktopPage />
                <Route path=path!("/messages/:id") view=DesktopPage />
                <Route path=path!("/search") view=DesktopPage />
                <Route path=path!("/notes") view=DesktopPage />
                <Route path=path!("/notes/:id") view=DesktopPage />
                <Route path=path!("/calendar") view=DesktopPage />
                <Route path=path!("/calendar/:date") view=DesktopPage />
                <Route path=path!("/news") view=DesktopPage />
                <Route path=path!("/news/:id") view=DesktopPage />
                <Route path=path!("/calculator") view=DesktopPage />
                <Route path=path!("/radio") view=DesktopPage />
                <Route path=path!("/todo") view=DesktopPage />
                <Route path=path!("/account") view=DesktopPage />
                // Signed out.
                <Route path=path!("/login") view=LoginPage />
                <Route path=path!("/setup") view=SetupPage />
                <Route path=path!("/recover") view=RecoverPage />
                <Route path=path!("/join") view=JoinPage />
            </Routes>
        </Router>
    }
}

/// The sky is the page background; this adds the light, hills and orbs.
/// Themes recolor it or leave out parts (see "Wallpaper" in main.css).
#[component]
fn Wallpaper() -> impl IntoView {
    view! {
        <div class="backdrop" aria-hidden="true">
            <svg class="landscape" viewBox="0 0 1600 900" preserveAspectRatio="xMidYMax slice">
                <defs>
                    <linearGradient id="wp-ray" x1="0" y1="0" x2="1" y2="0">
                        <stop offset="0" class="ray-out" />
                        <stop offset="0.5" class="ray-in" />
                        <stop offset="1" class="ray-out" />
                    </linearGradient>
                    <linearGradient id="wp-far" x1="0" y1="0" x2="0" y2="1">
                        <stop offset="0" class="far-top" />
                        <stop offset="1" class="far-bottom" />
                    </linearGradient>
                    <linearGradient id="wp-mid" x1="0" y1="0" x2="0" y2="1">
                        <stop offset="0" class="mid-top" />
                        <stop offset="1" class="mid-bottom" />
                    </linearGradient>
                    <linearGradient id="wp-near" x1="0" y1="0" x2="0.15" y2="1">
                        <stop offset="0" class="near-top" />
                        <stop offset="0.45" class="near-mid" />
                        <stop offset="1" class="near-bottom" />
                    </linearGradient>
                    <radialGradient id="wp-cloud">
                        <stop offset="0" stop-color="#fff" stop-opacity="0.95" />
                        <stop offset="0.6" stop-color="#fff" stop-opacity="0.5" />
                        <stop offset="1" stop-color="#fff" stop-opacity="0" />
                    </radialGradient>
                </defs>
                <g class="rays" fill="url(#wp-ray)">
                    <path d="M-100 470C260 250 560 620 940 400S1460 120 1720 250V330C1440 230 1250 300 960 470S300 420 -100 590Z" />
                    <path d="M-100 330C300 520 640 180 1000 300S1500 520 1720 380V420C1480 580 1200 420 990 352S320 590 -100 410Z" />
                    <path d="M-100 610C340 480 700 690 1080 520S1520 330 1720 420V440C1500 380 1330 440 1090 548S360 540 -100 650Z" />
                </g>
                <g class="clouds" fill="url(#wp-cloud)">
                    <ellipse cx="330" cy="560" rx="210" ry="46" />
                    <ellipse cx="430" cy="530" rx="120" ry="52" />
                    <ellipse cx="250" cy="540" rx="90" ry="38" />
                    <ellipse cx="1180" cy="500" rx="230" ry="40" />
                    <ellipse cx="1110" cy="474" rx="110" ry="46" />
                    <ellipse cx="1270" cy="480" rx="90" ry="34" />
                </g>
                <g class="hills">
                    <path fill="url(#wp-far)" d="M0 690C220 610 420 640 640 680S1120 590 1600 660V900H0Z" />
                    <path fill="url(#wp-mid)" d="M0 770C260 800 520 690 860 700S1360 790 1600 720V900H0Z" />
                    <path fill="url(#wp-near)" d="M0 742C210 700 430 742 690 812S1240 880 1600 816V900H0Z" />
                    <path class="hill-light" fill="none" d="M0 743C210 701 430 743 690 813S1240 881 1600 817" />
                </g>
            </svg>
            {(0..9).map(|i| view! { <span class=format!("orb orb-{i}")></span> }).collect_view()}
        </div>
    }
}

/// Menu for switching themes and the pointer. The choices are saved in this
/// browser's localStorage and applied to `<html>` at once.
#[component]
pub fn ThemePicker(
    /// Open the menu upwards, for use in the taskbar.
    #[prop(optional)]
    up: bool,
) -> impl IntoView {
    let current = RwSignal::new(THEMES[0].0.to_string());
    let open = RwSignal::new(false);
    // Read what the boot script applied (browser only).
    Effect::new(move |_| {
        if let Some(t) = document().document_element().and_then(|e| e.get_attribute("data-theme")) {
            if THEMES.iter().any(|&(id, ..)| id == t) {
                current.set(t);
            }
        }
    });
    let own_pointer = RwSignal::new(true);
    Effect::new(move |_| {
        let attribute = document().document_element().and_then(|e| e.get_attribute("data-pointer"));
        own_pointer.set(attribute.as_deref() != Some("system"));
    });
    let choose_pointer = move |own: bool| {
        own_pointer.set(own);
        let value = if own { "terrarium" } else { "system" };
        if let Some(root) = document().document_element() {
            let _ = root.set_attribute("data-pointer", value);
        }
        if let Ok(Some(storage)) = window().local_storage() {
            let _ = storage.set_item(POINTER_KEY, value);
        }
    };
    let choose = move |id: &'static str| {
        current.set(id.to_string());
        open.set(false);
        if let Some(root) = document().document_element() {
            let _ = root.set_attribute("data-theme", id);
        }
        if let Ok(Some(storage)) = window().local_storage() {
            let _ = storage.set_item(THEME_KEY, id);
        }
    };
    let name = move || {
        current.with(|c| THEMES.iter().find(|&&(id, ..)| id == c).map_or(THEMES[0].1, |&(_, n, _)| n))
    };

    view! {
        <div
            class="theme-picker"
            class:up=up
            on:keydown=move |ev| {
                if ev.key() == "Escape" {
                    open.set(false);
                }
            }
        >
            <button
                class="theme-btn"
                aria-haspopup="menu"
                aria-expanded=move || open.get().to_string()
                title=move || format!("Theme: {}", name())
                on:click=move |_| open.update(|o| *o = !*o)
            >
                <span class="theme-swatch" aria-hidden="true"></span>
                <span class="theme-btn-label">"Theme"</span>
            </button>
            <Show when=move || open.get()>
                <div class="menu-scrim" on:click=move |_| open.set(false)></div>
                <div class="theme-menu" role="menu" aria-label="Theme">
                    <div class="theme-menu-head">"Choose a theme"</div>
                    {THEMES
                        .iter()
                        .map(|&(id, label, blurb)| {
                            let active = move || current.with(|c| c == id);
                            view! {
                                <button
                                    class="theme-option"
                                    class:active=active
                                    role="menuitemradio"
                                    aria-checked=move || active().to_string()
                                    on:click=move |_| choose(id)
                                >
                                    <span class=format!("theme-preview preview-{id}") aria-hidden="true">
                                        <i></i>
                                        <i></i>
                                        <i></i>
                                    </span>
                                    <span>
                                        <b>{label}</b>
                                        <small>{blurb}</small>
                                    </span>
                                    <span class="tick" aria-hidden="true">{move || active().then_some("✓")}</span>
                                </button>
                            }
                        })
                        .collect_view()}
                    <label class="theme-pointer">
                        <input
                            type="checkbox"
                            prop:checked=move || own_pointer.get()
                            on:change=move |ev| choose_pointer(event_target_checked(&ev))
                        />
                        "Terrarium's own mouse pointer"
                    </label>
                </div>
            </Show>
        </div>
    }
}

/// ("14:05", "Tuesday, 10 November 2026", "10/11/2026") in the viewer's
/// language and format.
pub fn clock_text(date: &js_sys::Date) -> (String, String, String) {
    let locale = window().navigator().language().unwrap_or_else(|| "en-US".into());
    let options = |pairs: &[(&str, &str)]| {
        let o = js_sys::Object::new();
        for (k, v) in pairs {
            let _ = js_sys::Reflect::set(&o, &(*k).into(), &(*v).into());
        }
        o
    };
    let time: String = date.to_locale_time_string_with_options(&locale, &options(&[("hour", "2-digit"), ("minute", "2-digit")])).into();
    let day: String = date
        .to_locale_date_string(&locale, &options(&[("weekday", "long"), ("day", "numeric"), ("month", "long"), ("year", "numeric")]))
        .into();
    let short: String = date.to_locale_date_string(&locale, &wasm_bindgen::JsValue::UNDEFINED).into();
    (time, day, short)
}
