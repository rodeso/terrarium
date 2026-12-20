//! Internet radio: find stations, save favorites and play them. One player
//! belongs to the whole page, so the music goes on when the Radio window is
//! closed; the app and the gadget are both remotes for it.
//!
//! The browser plays a station straight from its own address. The server
//! only looks stations up (`stations.rs`) and keeps favorites.

use crate::chat::error_text;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use wasm_bindgen::prelude::*;

// ======================================================================
// Types shared by server and browser
// ======================================================================

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Station {
    /// Its id in the directory.
    pub id: String,
    pub name: String,
    /// Where the stream is.
    pub url: String,
    pub homepage: Option<String>,
    pub tags: Vec<String>,
    pub country: String,
    pub codec: String,
    /// In kbit/s; 0 if unknown.
    pub bitrate: u32,
}

impl Station {
    /// "Portugal · jazz, soul · MP3 128k"
    fn details(&self) -> String {
        let quality = match (self.codec.as_str(), self.bitrate) {
            (codec, 0) => codec.to_string(),
            (codec, rate) => format!("{codec} {rate}k").trim().to_string(),
        };
        [self.country.clone(), self.tags.join(", "), quality].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
    }
}

/// The genres offered as buttons, by their names in the directory.
const GENRES: [&str; 12] =
    ["jazz", "classical", "lofi", "ambient", "chillout", "electronic", "rock", "pop", "soul", "folk", "80s", "news"];

// ======================================================================
// Server functions
// ======================================================================

/// Finds stations by genre, or by name, genre and country; the most popular
/// ones if `query` is empty.
#[server]
pub async fn find_stations(query: String, genre: bool) -> Result<Vec<Station>, ServerFnError> {
    use crate::stations::{Find, find};
    crate::accounts::current_user().await?;
    let what = match query.trim() {
        "" => Find::Popular,
        q if genre => Find::Genre(q.into()),
        q => Find::Text(q.into()),
    };
    find(&crate::server::state().await?.http, what).await.map_err(ServerFnError::new)
}

#[server]
pub async fn favorite_stations() -> Result<Vec<Station>, ServerFnError> {
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.stations(user.owner()).await.map_err(ServerFnError::new)
}

#[server]
pub async fn add_favorite_station(station: Station) -> Result<(), ServerFnError> {
    let user = crate::accounts::current_user().await?;
    let station = crate::stations::tidy(station).ok_or_else(|| ServerFnError::new("That station can't be saved"))?;
    crate::server::state().await?.db.add_station(user.owner(), station).await.map_err(ServerFnError::new)
}

#[server]
pub async fn remove_favorite_station(id: String) -> Result<(), ServerFnError> {
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.remove_station(user.owner(), id).await.map_err(ServerFnError::new)
}

// ======================================================================
// The player
// ======================================================================

/// How long a station may stay silent before giving up on it.
const PATIENCE: Duration = Duration::from_secs(20);
const VOLUME_KEY: &str = "radio-volume";
/// How often the dancing bars move. A CSS animation would be smoother, but
/// redraws the glass around it at the screen's full rate for as long as the
/// music plays.
const BEAT: Duration = Duration::from_millis(280);

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Stopped,
    /// Connecting, or waiting for more sound.
    Waiting,
    Playing,
    Failed(String),
}

#[derive(Clone, Copy)]
pub struct Radio {
    /// The station playing, or the last one that did.
    station: RwSignal<Option<Station>>,
    status: RwSignal<Status>,
    /// 0 to 1.
    volume: RwSignal<f64>,
    favorites: RwSignal<Vec<Station>>,
    favorites_loaded: RwSignal<bool>,
    /// Why favorites couldn't be loaded or saved.
    error: RwSignal<Option<String>>,
    audio: NodeRef<html::Audio>,
    /// Counts up while a station plays, to move the bars.
    beat: RwSignal<usize>,
    /// Goes up whenever the player does something else, so an old timer
    /// knows it's out of date.
    turn: StoredValue<u32>,
}

impl Default for Radio {
    fn default() -> Self {
        Self::new()
    }
}

impl Radio {
    pub fn new() -> Self {
        Self {
            station: RwSignal::new(None),
            status: RwSignal::new(Status::Stopped),
            volume: RwSignal::new(0.8),
            favorites: RwSignal::new(Vec::new()),
            favorites_loaded: RwSignal::new(false),
            error: RwSignal::new(None),
            audio: NodeRef::new(),
            beat: RwSignal::new(0),
            turn: StoredValue::new(0),
        }
    }

    /// Playing, or about to.
    pub fn on(&self) -> bool {
        self.status.with(|s| matches!(s, Status::Waiting | Status::Playing))
    }

    fn is_current(&self, id: &str) -> bool {
        self.station.with(|s| s.as_ref().is_some_and(|s| s.id == id))
    }

    fn next_turn(&self) -> u32 {
        self.turn.update_value(|t| *t += 1);
        self.turn.get_value()
    }

    /// Shows that nothing is heard yet, and gives up if that goes on.
    fn wait(self) {
        self.status.set(Status::Waiting);
        let turn = self.next_turn();
        set_timeout(
            move || {
                if self.turn.try_get_value() == Some(turn) {
                    self.fail("This station isn't answering. It may be off the air.");
                }
            },
            PATIENCE,
        );
    }

    fn play(self, station: Station) {
        let Some(audio) = self.audio.get_untracked() else { return };
        audio.set_src(&station.url);
        media::show(&station.name, &station.details());
        self.station.set(Some(station));
        self.wait();
        let Ok(started) = audio.play() else { return };
        let turn = self.turn.get_value();
        spawn_local(async move {
            // Other problems arrive as the element's `error` event.
            if let Err(e) = wasm_bindgen_futures::JsFuture::from(started).await
                && e.dyn_ref::<web_sys::DomException>().is_some_and(|e| e.name() == "NotAllowedError")
                && self.turn.try_get_value() == Some(turn)
            {
                self.fail("Your browser blocked the sound. Press play again.");
            }
        });
    }

    /// Stops and hangs up: a live stream would keep downloading otherwise.
    fn stop(self) {
        self.next_turn();
        self.status.set(Status::Stopped);
        self.hang_up();
    }

    fn fail(self, why: &str) {
        self.next_turn();
        self.status.set(Status::Failed(why.into()));
        self.hang_up();
    }

    fn hang_up(self) {
        if let Some(audio) = self.audio.get_untracked() {
            let _ = audio.pause();
            let _ = audio.remove_attribute("src");
            audio.load();
        }
    }

    /// The big button: stops, or plays the last station or first favorite.
    fn toggle(self) {
        if untrack(|| self.on()) {
            return self.stop();
        }
        if let Some(s) = self.station.get_untracked().or_else(|| self.favorites.with_untracked(|f| f.first().cloned())) {
            self.play(s);
        }
    }

    /// Plays the next (1) or previous (-1) favorite.
    fn step(self, by: isize) {
        let to = self.favorites.with_untracked(|list| {
            let at = self.station.with_untracked(|s| s.as_ref().and_then(|s| list.iter().position(|f| f.id == s.id)));
            stepped(at, by, list.len()).map(|i| list[i].clone())
        });
        if let Some(station) = to {
            self.play(station);
        }
    }

    /// Fetches favorites the first time something shows them.
    fn load_favorites(self) {
        if !self.favorites_loaded.get_untracked() {
            self.reload_favorites();
        }
    }

    fn reload_favorites(self) {
        spawn_local(async move {
            match favorite_stations().await {
                Ok(list) => {
                    self.favorites.set(list);
                    self.favorites_loaded.set(true);
                }
                Err(e) => self.error.set(Some(error_text(e))),
            }
        });
    }

    fn is_favorite(&self, id: &str) -> bool {
        self.favorites.with(|l| l.iter().any(|s| s.id == id))
    }

    /// Shows at once, and goes back to what the server has if it refuses.
    fn toggle_favorite(self, station: Station) {
        self.error.set(None);
        let saved = untrack(|| self.is_favorite(&station.id));
        self.favorites.update(|l| {
            if saved {
                l.retain(|s| s.id != station.id);
            } else {
                l.push(station.clone());
            }
        });
        spawn_local(async move {
            let result = if saved { remove_favorite_station(station.id).await } else { add_favorite_station(station).await };
            if let Err(e) = result {
                self.error.set(Some(error_text(e)));
                self.reload_favorites();
            }
        });
    }
}

/// The place `by` steps from `at` in a list of `len`, going round at the
/// ends. From nowhere, forward starts at the first and back at the last.
fn stepped(at: Option<usize>, by: isize, len: usize) -> Option<usize> {
    let from = match at {
        Some(i) => i as isize,
        None if by > 0 => -1,
        None => 0,
    };
    (len > 0).then(|| (from + by).rem_euclid(len as isize) as usize)
}

/// The sound itself, invisible. It sits outside the pages so that nothing
/// on the desktop can interrupt it.
#[component]
pub fn RadioPlayer() -> impl IntoView {
    let radio = expect_context::<Radio>();
    let storage = || window().local_storage().ok().flatten();

    Effect::new(move |_| {
        let saved = storage().and_then(|s| s.get_item(VOLUME_KEY).ok().flatten()).and_then(|v| v.parse::<f64>().ok());
        if let Some(v) = saved.filter(|v| (0.0..=1.0).contains(v)) {
            radio.volume.set(v);
        }
        media::connect(radio);
    });
    Effect::new(move |before: Option<()>| {
        let volume = radio.volume.get();
        if let Some(audio) = radio.audio.get() {
            audio.set_volume(volume);
        }
        // The first run still has the built-in volume.
        if before.is_some() && let Some(s) = storage() {
            let _ = s.set_item(VOLUME_KEY, &format!("{volume:.2}"));
        }
    });

    let playing = Memo::new(move |_| radio.status.get() == Status::Playing);
    Effect::new(move |timer: Option<Option<IntervalHandle>>| {
        if let Some(timer) = timer.flatten() {
            timer.clear();
        }
        playing.get().then(|| set_interval_with_handle(move || radio.beat.update(|b| *b = b.wrapping_add(1)), BEAT).ok()).flatten()
    });

    let on = move || untrack(|| radio.on());
    view! {
        <audio
            node_ref=radio.audio
            preload="none"
            on:playing=move |_| {
                if on() {
                    radio.next_turn();
                    radio.status.set(Status::Playing);
                }
            }
            on:waiting=move |_| {
                if radio.status.get_untracked() == Status::Playing {
                    radio.wait();
                }
            }
            // Paused from outside, such as by unplugging headphones.
            on:pause=move |_| {
                let paused = radio.audio.get_untracked().is_some_and(|a| a.paused());
                if paused && radio.status.get_untracked() == Status::Playing {
                    radio.stop();
                }
            }
            on:ended=move |_| {
                if on() {
                    radio.fail("The station stopped sending.");
                }
            }
            on:error=move |_| {
                if on() {
                    radio.fail("This station is off the air, or this browser can't play it.");
                }
            }
        ></audio>
    }
}

/// The system's own media controls: keyboard keys, headphone buttons and a
/// phone's lock screen. (web-sys still counts this interface as unstable.)
mod media {
    use super::Radio;
    use leptos::prelude::{untrack, window};
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        type MediaSession;
        #[wasm_bindgen(method, setter)]
        fn set_metadata(this: &MediaSession, metadata: &MediaMetadata);
        #[wasm_bindgen(method, catch, js_name = setActionHandler)]
        fn set_action_handler(this: &MediaSession, action: &str, handler: &JsValue) -> Result<(), JsValue>;

        type MediaMetadata;
        #[wasm_bindgen(constructor, catch)]
        fn new(init: &JsValue) -> Result<MediaMetadata, JsValue>;
    }

    /// None in browsers without it.
    fn session() -> Option<MediaSession> {
        let session = js_sys::Reflect::get(&window().navigator(), &"mediaSession".into()).ok()?;
        (!session.is_undefined() && !session.is_null()).then(|| session.unchecked_into())
    }

    pub fn show(title: &str, artist: &str) {
        let Some(session) = session() else { return };
        let init = js_sys::Object::new();
        for (key, value) in [("title", title), ("artist", artist), ("album", "Terrarium Radio")] {
            let _ = js_sys::Reflect::set(&init, &key.into(), &value.into());
        }
        if let Ok(metadata) = MediaMetadata::new(&init) {
            session.set_metadata(&metadata);
        }
    }

    pub fn connect(radio: Radio) {
        let Some(session) = session() else { return };
        let on = |action: &str, run: Box<dyn FnMut()>| {
            // An action this browser doesn't know is refused; that's fine.
            let _ = session.set_action_handler(action, &Closure::wrap(run).into_js_value());
        };
        on("play", Box::new(move || {
            if !untrack(|| radio.on()) {
                radio.toggle();
            }
        }));
        on("pause", Box::new(move || radio.stop()));
        on("stop", Box::new(move || radio.stop()));
        on("nexttrack", Box::new(move || radio.step(1)));
        on("previoustrack", Box::new(move || radio.step(-1)));
    }
}

// ======================================================================
// Remotes
// ======================================================================

/// Previous, play or stop, and next.
#[component]
fn Transport() -> impl IntoView {
    let radio = expect_context::<Radio>();
    let no_favorites = move || radio.favorites.with(Vec::is_empty);
    let nothing = move || no_favorites() && radio.station.with(Option::is_none);
    let label = move || if radio.on() { "Stop" } else { "Play" };
    view! {
        <div class="transport">
            <button type="button" class="transport-step" title="Previous favorite" aria-label="Previous favorite" disabled=no_favorites on:click=move |_| radio.step(-1)>
                <svg viewBox="0 0 20 20" aria-hidden="true"><path d="M4 4h2.500v12H4zM16.500 4v12L7.500 10z" /></svg>
            </button>
            <button type="button" class="transport-play" title=label aria-label=label disabled=nothing on:click=move |_| radio.toggle()>
                <svg viewBox="0 0 20 20" aria-hidden="true">
                    <path d=move || if radio.on() { "M5 5h10v10H5z" } else { "M6 3.500v13L17 10z" } />
                </svg>
            </button>
            <button type="button" class="transport-step" title="Next favorite" aria-label="Next favorite" disabled=no_favorites on:click=move |_| radio.step(1)>
                <svg viewBox="0 0 20 20" aria-hidden="true"><path d="M13.500 4H16v12h-2.500zM3.500 4v12l9-6z" /></svg>
            </button>
        </div>
    }
}

/// How tall a bar is at a beat, from 0 to 1. Not the real sound, which
/// browsers don't let pages look at for most stations.
fn bar_height(beat: usize, bar: usize) -> f64 {
    const HEIGHTS: [f64; 11] = [0.35, 0.8, 0.5, 1.0, 0.25, 0.65, 0.9, 0.4, 0.75, 0.3, 0.6];
    HEIGHTS[(beat % HEIGHTS.len() * (bar + 1) + bar * 3) % HEIGHTS.len()]
}

/// Bars that dance while a station plays.
#[component]
fn Bars() -> impl IntoView {
    let radio = expect_context::<Radio>();
    view! {
        <span class="radio-bars" class:playing=move || radio.status.get() == Status::Playing aria-hidden="true">
            {(0..4)
                .map(|bar| view! {
                    <i style:transform=move || (radio.status.get() == Status::Playing).then(|| format!("scaleY({})", bar_height(radio.beat.get(), bar)))></i>
                })
                .collect_view()}
        </span>
    }
}

/// What the player is doing, in words.
fn status_line(radio: Radio) -> String {
    match radio.status.get() {
        Status::Failed(why) => why,
        Status::Waiting => "Connecting…".into(),
        Status::Playing => radio.station.with(|s| s.as_ref().map(Station::details)).filter(|d| !d.is_empty()).unwrap_or_else(|| "Playing".into()),
        Status::Stopped if radio.station.with(Option::is_some) => "Stopped".into(),
        Status::Stopped => "Pick a station to start listening".into(),
    }
}

#[component]
pub fn RadioGadget() -> impl IntoView {
    let radio = expect_context::<Radio>();
    radio.load_favorites();
    // With nothing played yet, the first favorite is what play would start.
    let name = move || {
        radio
            .station
            .with(|s| s.as_ref().map(|s| s.name.clone()))
            .or_else(|| radio.favorites.with(|f| f.first().map(|s| s.name.clone())))
            .unwrap_or_else(|| "Radio".into())
    };
    let line = move || match radio.status.get() {
        Status::Stopped if radio.station.with(Option::is_none) && !radio.favorites.with(Vec::is_empty) => "Ready to play".into(),
        _ => status_line(radio),
    };
    view! {
        <div class="radio-gadget">
            <a class="radio-display" href="/radio" title="Open Radio">
                <Bars />
                <span class="radio-display-text">
                    <b>{name}</b>
                    <span class:failed=move || matches!(radio.status.get(), Status::Failed(_))>{line}</span>
                </span>
            </a>
            <Transport />
        </div>
    }
}

// ======================================================================
// App
// ======================================================================

#[component]
pub fn RadioPage() -> impl IntoView {
    let radio = expect_context::<Radio>();
    radio.load_favorites();
    // None until chosen: favorites if there are any.
    let chosen: RwSignal<Option<bool>> = RwSignal::new(None);
    let finding = Memo::new(move |_| chosen.get().unwrap_or_else(|| radio.favorites_loaded.get() && radio.favorites.with_untracked(Vec::is_empty)));

    let heart_current = move || {
        radio.station.get().map(|s| view! { <Heart station=s /> })
    };

    view! {
        <section class="pane radio-pane">
            <div class="radio-deck">
                <div class="radio-display" aria-live="polite">
                    <Bars />
                    <span class="radio-display-text">
                        <b>{move || radio.station.with(|s| s.as_ref().map_or("Radio".to_string(), |s| s.name.clone()))}</b>
                        <span class:failed=move || matches!(radio.status.get(), Status::Failed(_))>{move || status_line(radio)}</span>
                    </span>
                    {heart_current}
                </div>
                <div class="radio-controls">
                    <Transport />
                    <label class="radio-volume">
                        <svg viewBox="0 0 20 20" aria-hidden="true">
                            <path d="M3 7.500h3L10.500 4v12L6 12.500H3z" />
                            <path class="sound" d="M13 7.200a4 4 0 0 1 0 5.600M15.300 5a7 7 0 0 1 0 10" />
                        </svg>
                        <input
                            type="range"
                            min="0"
                            max="1"
                            step="0.01"
                            aria-label="Volume"
                            prop:value=move || radio.volume.get().to_string()
                            on:input=move |ev| {
                                if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                                    radio.volume.set(v.clamp(0.0, 1.0));
                                }
                            }
                        />
                    </label>
                </div>
            </div>
            <div class="toolbar">
                <div class="segmented" role="group" aria-label="Show">
                    <button type="button" class:active=move || !finding.get() aria-pressed=move || (!finding.get()).to_string() on:click=move |_| chosen.set(Some(false))>
                        "Favorites"
                    </button>
                    <button type="button" class:active=move || finding.get() aria-pressed=move || finding.get().to_string() on:click=move |_| chosen.set(Some(true))>
                        "Find stations"
                    </button>
                </div>
            </div>
            <div class="radio-body">
                {move || radio.error.get().map(|e| view! { <p class="radio-error" role="alert">{e}</p> })}
                <Show when=move || finding.get() fallback=move || view! { <Favorites on_find=move || chosen.set(Some(true)) /> }>
                    <FindStations />
                </Show>
            </div>
        </section>
    }
}

#[component]
fn Favorites(on_find: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let radio = expect_context::<Radio>();
    view! {
        <Show when=move || radio.favorites_loaded.get() && radio.favorites.with(Vec::is_empty)>
            <div class="radio-none">
                <p>"No favorites yet. Press the heart on a station to keep it here."</p>
                <button type="button" class="aero-btn" on:click=move |_| on_find()>"Find stations"</button>
            </div>
        </Show>
        <StationList stations=radio.favorites />
    }
}

#[component]
fn FindStations() -> impl IntoView {
    let text = RwSignal::new(String::new());
    let genre: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let found: RwSignal<Vec<Station>> = RwSignal::new(Vec::new());
    let busy = RwSignal::new(false);
    let note: RwSignal<Option<String>> = RwSignal::new(None);
    let heading = RwSignal::new(String::new());
    let asked = StoredValue::new(0u32);

    let find = move |query: String, by_genre: bool| {
        asked.update_value(|n| *n += 1);
        let turn = asked.get_value();
        busy.set(true);
        note.set(None);
        spawn_local(async move {
            let result = find_stations(query.clone(), by_genre).await;
            // Only the latest search counts, and only while it's on screen.
            if asked.try_get_value() != Some(turn) {
                return;
            }
            busy.set(false);
            match result {
                Ok(list) => {
                    heading.set(if query.is_empty() { "Popular right now".into() } else { format!("Stations for “{query}”") });
                    if list.is_empty() {
                        note.set(Some("No stations found. Try another word, such as a genre or a country.".into()));
                    }
                    found.set(list);
                }
                Err(e) => note.set(Some(error_text(e))),
            }
        });
    };
    find(String::new(), false);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        genre.set(None);
        find(text.get_untracked().trim().to_string(), false);
    };

    view! {
        <form class="search-form" role="search" on:submit=submit>
            <span class="search-field-icon" aria-hidden="true"></span>
            <input
                type="search"
                placeholder="Name, genre or country"
                aria-label="Find stations by name, genre or country"
                autocomplete="off"
                prop:value=move || text.get()
                on:input=move |ev| text.set(event_target_value(&ev))
            />
            <button class="aero-btn" type="submit">"Find"</button>
        </form>
        <div class="radio-genres" role="group" aria-label="Genres">
            {GENRES
                .into_iter()
                .map(|g| view! {
                    <button
                        type="button"
                        class:active=move || genre.get() == Some(g)
                        aria-pressed=move || (genre.get() == Some(g)).to_string()
                        on:click=move |_| {
                            // Pressed again, it goes back to popular stations.
                            let on = genre.get_untracked() != Some(g);
                            text.set(String::new());
                            genre.set(on.then_some(g));
                            find(if on { g.into() } else { String::new() }, on);
                        }
                    >
                        {g}
                    </button>
                })
                .collect_view()}
        </div>
        <p class="radio-heading" role="status">
            {move || if busy.get() { "Looking for stations…".to_string() } else { note.get().unwrap_or_else(|| heading.get()) }}
        </p>
        <StationList stations=found />
        <Show when=move || !found.with(Vec::is_empty)>
            <p class="radio-credit">
                "Stations from "
                <a href="https://www.radio-browser.info" target="_blank" rel="noopener noreferrer">"Radio Browser"</a>
                ", a free directory kept by volunteers."
            </p>
        </Show>
    }
}

#[component]
fn StationList(stations: RwSignal<Vec<Station>>) -> impl IntoView {
    let radio = expect_context::<Radio>();
    view! {
        <ul class="station-list">
            <For
                each=move || stations.get()
                key=|s| s.id.clone()
                children=move |s| {
                    let (id, station) = (StoredValue::new(s.id.clone()), StoredValue::new(s.clone()));
                    let current = move || id.with_value(|id| radio.is_current(id));
                    let playing = move || current() && radio.on();
                    view! {
                        <li class:current=current>
                            <button
                                type="button"
                                class="station"
                                title=move || if playing() { "Stop" } else { "Play" }
                                aria-pressed=move || playing().to_string()
                                on:click=move |_| if untrack(playing) { radio.stop() } else { radio.play(station.get_value()) }
                            >
                                <span class="station-mark" aria-hidden="true">
                                    {move || if playing() {
                                        view! { <Bars /> }.into_any()
                                    } else {
                                        view! { <svg viewBox="0 0 20 20"><path d="M6 3.500v13L17 10z" /></svg> }.into_any()
                                    }}
                                </span>
                                <span class="station-text">
                                    <b>{s.name.clone()}</b>
                                    <span>{s.details()}</span>
                                </span>
                            </button>
                            <Heart station=s />
                        </li>
                    }
                }
            />
        </ul>
    }
}

/// Adds a station to favorites, or takes it out.
#[component]
fn Heart(station: Station) -> impl IntoView {
    let radio = expect_context::<Radio>();
    let id = station.id.clone();
    let saved = Memo::new(move |_| radio.is_favorite(&id));
    let label = format!("Favorite {}", station.name);
    view! {
        <button
            type="button"
            class="heart"
            class:saved=move || saved.get()
            title=move || if saved.get() { "Remove from favorites" } else { "Add to favorites" }
            aria-label=label
            aria-pressed=move || saved.get().to_string()
            on:click=move |_| radio.toggle_favorite(station.clone())
        >
            <svg viewBox="0 0 20 20" aria-hidden="true">
                <path d="M10 17C4.500 12.800 2 10.200 2 7a4.200 4.200 0 0 1 8-1.900A4.200 4.200 0 0 1 18 7c0 3.200-2.500 5.800-8 10z" />
            </svg>
        </button>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_go_round() {
        assert_eq!(stepped(Some(0), 1, 3), Some(1));
        assert_eq!(stepped(Some(2), 1, 3), Some(0));
        assert_eq!(stepped(Some(0), -1, 3), Some(2));
        assert_eq!((stepped(None, 1, 3), stepped(None, -1, 3)), (Some(0), Some(2)));
        assert_eq!(stepped(None, 1, 0), None);
    }

    #[test]
    fn details_skip_what_is_unknown() {
        let mut s = Station {
            id: "x".into(),
            name: "X".into(),
            url: String::new(),
            homepage: None,
            tags: vec!["jazz".into(), "soul".into()],
            country: "Portugal".into(),
            codec: "MP3".into(),
            bitrate: 128,
        };
        assert_eq!(s.details(), "Portugal · jazz, soul · MP3 128k");
        (s.tags, s.codec, s.bitrate) = (vec![], String::new(), 0);
        assert_eq!(s.details(), "Portugal");
    }
}
