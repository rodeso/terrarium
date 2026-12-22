//! The desktop: every app runs in its own window that can be moved, resized,
//! snapped, minimized and closed, with a taskbar and Start menu to open them.
//!
//! Windows aren't routes. Each keeps its own address ("/notes/12") in a
//! signal, and clicks on links between apps are caught here and sent to the
//! right window. A page address still works from outside: opening
//! /notes/12 shows the desktop with that note's window open.
//!
//! Which windows are open, and where, is remembered in this browser. The
//! server doesn't know the layout, so windows and gadgets are only drawn
//! once the page runs in the browser.

use crate::app::{ThemePicker, clock_text};
use crate::auth::{AccountPage, auth_status, lock_now};
use crate::calculator::CalculatorPage;
use crate::calendar::{CalendarPage, today};
use crate::chat::{Chat, ChatPage};
use crate::dates::Date;
use crate::gadgets::{Gadget, GadgetKind, Gadgets, SavedSpot};
use crate::messages::{Count, MessagesPage};
use crate::messenger::Messenger;
use crate::news::NewsPage;
use crate::notes::NotesPage;
use crate::radio::RadioPage;
use crate::search::{self, SearchPage};
use crate::todos::{TodoPage, Todos};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsCast;

/// Must match `--taskbar` in style/main.css.
const TASKBAR: f64 = 48.0;
/// Phones: one app at a time with a row of tabs, instead of a desktop.
/// Must match the phone media query in style/main.css.
const PHONE: &str = "(max-width: 759.98px), (max-height: 499.98px) and (pointer: coarse)";
/// How far the pointer moves before a press becomes a drag.
pub(crate) const DRAG_SLOP: f64 = 4.0;
/// Where the layout is kept in localStorage.
const LAYOUT_KEY: &str = "desktop";

// ======================================================================
// Apps
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppId {
    Chat,
    Messages,
    Search,
    Calendar,
    Notes,
    News,
    Calculator,
    Radio,
    Todo,
    Account,
}

/// To add an app: add it here, in [`AppId::about`] and [`AppPage`], and add
/// its addresses to the routes in `app.rs`.
const APPS: [AppId; 10] = [
    AppId::Chat,
    AppId::Messages,
    AppId::Search,
    AppId::Calendar,
    AppId::Notes,
    AppId::News,
    AppId::Calculator,
    AppId::Radio,
    AppId::Todo,
    AppId::Account,
];

struct About {
    label: &'static str,
    /// The app's address; "/notes/12" also belongs to "/notes".
    path: &'static str,
    icon: &'static str,
    /// The size a new window gets.
    size: (f64, f64),
    /// Smallest useful size.
    min: (f64, f64),
}

impl AppId {
    fn about(self) -> About {
        let (label, path, icon, size, min) = match self {
            AppId::Chat => ("Chat", "/chat", "icon-chat", (820.0, 620.0), (340.0, 340.0)),
            AppId::Messages => ("Messages", "/messages", "icon-messages", (820.0, 600.0), (340.0, 360.0)),
            AppId::Search => ("Search", "/search", "icon-search", (760.0, 600.0), (340.0, 280.0)),
            AppId::Calendar => ("Calendar", "/calendar", "icon-calendar", (960.0, 620.0), (340.0, 380.0)),
            AppId::Notes => ("Notes", "/notes", "icon-notes", (860.0, 580.0), (340.0, 300.0)),
            AppId::News => ("Newsstand", "/news", "icon-news", (960.0, 640.0), (340.0, 320.0)),
            AppId::Calculator => ("Calculator", "/calculator", "icon-calc", (760.0, 600.0), (320.0, 420.0)),
            AppId::Radio => ("Radio", "/radio", "icon-radio", (600.0, 600.0), (320.0, 380.0)),
            AppId::Todo => ("To-do", "/todo", "icon-todo", (360.0, 460.0), (280.0, 260.0)),
            AppId::Account => ("Account", "/account", "icon-account", (640.0, 620.0), (340.0, 320.0)),
        };
        About { label, path, icon, size, min }
    }

    /// Has a desktop icon and a place in the taskbar and Start menu. Account
    /// is reached by the username instead, and the to-do list is a gadget
    /// there; its app is for phones.
    fn pinned(self) -> bool {
        !matches!(self, AppId::Todo | AppId::Account)
    }

    /// The app an address belongs to: "/notes/12" → Notes.
    fn from_path(path: &str) -> Option<Self> {
        let path = path.split(['?', '#']).next().unwrap_or_default();
        APPS.into_iter().find(|a| path.strip_prefix(a.about().path).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
    }
}

// ======================================================================
// Windows
// ======================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Snap {
    /// Floating, at its own position and size.
    #[default]
    None,
    Full,
    Left,
    Right,
}

/// One app's window. There is always exactly one per app; `open` says
/// whether it's on the desktop. Pages get theirs with
/// `expect_context::<Win>()`.
#[derive(Clone, Copy)]
pub struct Win {
    app: AppId,
    /// What the window shows: "/notes/12", "/search?q=rust".
    address: RwSignal<String>,
    /// What's open in the app, for the title bar ("Groceries").
    pub caption: RwSignal<Option<String>>,
    open: RwSignal<bool>,
    minimized: RwSignal<bool>,
    snap: RwSignal<Snap>,
    /// Where it floats when it isn't snapped. Zero-sized until first opened.
    rect: RwSignal<Rect>,
    /// Stacking order; higher is in front.
    z: RwSignal<u32>,
}

impl Win {
    fn new(app: AppId) -> Self {
        Self {
            app,
            address: RwSignal::new(app.about().path.to_string()),
            caption: RwSignal::new(None),
            open: RwSignal::new(false),
            minimized: RwSignal::new(false),
            snap: RwSignal::new(Snap::None),
            rect: RwSignal::new(Rect::default()),
            z: RwSignal::new(0),
        }
    }

    /// The part of the address after the app: "12" in "/notes/12".
    pub fn item(&self) -> Option<String> {
        self.address.with(|a| {
            let path = a.split(['?', '#']).next().unwrap_or_default();
            path.strip_prefix(self.app.about().path)?.strip_prefix('/').filter(|s| !s.is_empty()).map(str::to_string)
        })
    }

    /// A value from the address's query: "rust" for "q" in "/search?q=rust".
    pub fn query(&self, name: &str) -> Option<String> {
        self.address.with(|a| search::query_value(a, name))
    }

    /// Shows something else in this window, without bringing it forward.
    pub fn go(&self, address: &str) {
        self.address.try_set(address.to_string());
    }

    fn title(&self) -> String {
        let label = self.app.about().label;
        match self.caption.get().filter(|c| !c.trim().is_empty()) {
            Some(c) => format!("{} - {label}", c.trim()),
            None => label.to_string(),
        }
    }

    fn visible(&self) -> bool {
        self.open.get() && !self.minimized.get()
    }

    fn dom_id(&self) -> String {
        format!("window{}", self.app.about().path.replace('/', "-"))
    }
}

/// Bumped when one app changes something another window may be showing, such
/// as the assistant adding an event while the calendar is open.
#[derive(Clone, Copy)]
pub struct Changes {
    pub notes: RwSignal<u32>,
    pub events: RwSignal<u32>,
    pub calculations: RwSignal<u32>,
    pub model: RwSignal<u32>,
}

impl Changes {
    pub fn new() -> Self {
        Self { notes: RwSignal::new(0), events: RwSignal::new(0), calculations: RwSignal::new(0), model: RwSignal::new(0) }
    }
}

impl Default for Changes {
    fn default() -> Self {
        Self::new()
    }
}

// ======================================================================
// The saved layout
// ======================================================================

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct SavedLayout {
    windows: Vec<SavedWindow>,
    gadgets: Vec<SavedGadget>,
}

#[derive(Serialize, Deserialize)]
struct SavedWindow {
    app: AppId,
    address: String,
    open: bool,
    minimized: bool,
    snap: Snap,
    rect: Rect,
    z: u32,
}

#[derive(Serialize, Deserialize)]
struct SavedGadget {
    kind: GadgetKind,
    shown: bool,
    spot: Option<SavedSpot>,
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

// ======================================================================
// Desktop state
// ======================================================================

#[derive(Clone, Copy)]
pub struct Desktop {
    windows: [Win; APPS.len()],
    focused: RwSignal<Option<AppId>>,
    /// The browser window's size.
    viewport: RwSignal<(f64, f64)>,
    /// Showing the phone layout (see [`PHONE`]).
    phone: RwSignal<bool>,
    /// Where the window being dragged would snap to if dropped now.
    preview: RwSignal<Snap>,
    /// Something is being dragged; the layout is saved when it's dropped.
    pub(crate) dragging: RwSignal<bool>,
    /// The saved layout has been applied (always false on the server).
    ready: RwSignal<bool>,
    pub gadgets: [Gadget; GadgetKind::ALL.len()],
    /// What "Show desktop" put away, to bring back on the second click.
    put_away: StoredValue<Vec<AppId>>,
    pub clock: RwSignal<Option<ClockTime>>,
    pub today: Memo<Option<Date>>,
    username: RwSignal<Option<String>>,
}

#[derive(Clone, PartialEq)]
pub struct ClockTime {
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// "14:05" in the viewer's format.
    pub time: String,
    /// "Tuesday, 10 November 2026"
    pub long_date: String,
    /// "10/11/2026"
    pub short_date: String,
    today: Date,
}

impl ClockTime {
    fn now() -> Self {
        let d = js_sys::Date::new_0();
        let (time, long_date, short_date) = clock_text(&d);
        Self { hour: d.get_hours(), minute: d.get_minutes(), second: d.get_seconds(), time, long_date, short_date, today: today() }
    }
}

impl Desktop {
    fn new() -> Self {
        let clock: RwSignal<Option<ClockTime>> = RwSignal::new(None);
        Self {
            windows: APPS.map(Win::new),
            focused: RwSignal::new(None),
            viewport: RwSignal::new((1280.0, 800.0)),
            phone: RwSignal::new(false),
            preview: RwSignal::new(Snap::None),
            dragging: RwSignal::new(false),
            ready: RwSignal::new(false),
            gadgets: GadgetKind::ALL.map(Gadget::new),
            put_away: StoredValue::new(Vec::new()),
            clock,
            today: Memo::new(move |_| clock.with(|c| c.as_ref().map(|c| c.today))),
            username: RwSignal::new(None),
        }
    }

    pub fn is_focused(&self, app: AppId) -> bool {
        self.focused.get() == Some(app) && self.win(app).visible()
    }

    fn win(&self, app: AppId) -> Win {
        self.windows[app as usize]
    }

    /// The area windows can use: everything above the taskbar.
    fn area(&self) -> (f64, f64) {
        let (w, h) = self.viewport.get();
        (w, (h - TASKBAR).max(200.0))
    }

    /// Where a window is drawn. A floating window that no longer fits
    /// (a smaller browser window, say) is drawn smaller or moved into
    /// reach, but keeps its own rectangle for when there's room again.
    fn placed(&self, win: &Win) -> Rect {
        let (w, h) = self.area();
        place(win.rect.get(), win.snap.get(), (w, h))
    }

    /// Opens an address in the app it belongs to. Returns false if it isn't
    /// an app's address.
    pub fn open(&self, address: &str) -> bool {
        let Some(app) = AppId::from_path(address) else { return false };
        let win = self.win(app);
        if win.address.with_untracked(|a| a != address) {
            win.address.set(address.to_string());
        }
        self.launch(app);
        true
    }

    /// Opens an app, or brings its window forward as it was left.
    pub fn launch(&self, app: AppId) {
        let win = self.win(app);
        if !win.open.get_untracked() {
            if win.rect.with_untracked(|r| r.w <= 0.0) {
                let others = self.windows.iter().filter(|w| w.open.get_untracked()).count();
                // Phones don't use it, so it's sized for a desktop in case
                // the browser window is widened later.
                let area = if self.phone.get_untracked() { (1280.0, 752.0) } else { untrack(|| self.area()) };
                win.rect.set(first_rect(app.about().size, area, others));
            }
            win.open.set(true);
        }
        win.minimized.set(false);
        self.focus(app);
        // Once it's drawn, put the keyboard in it: in its main field if it
        // has one, otherwise on the window itself.
        request_animation_frame(move || {
            let Some(frame) = document().get_element_by_id(&win.dom_id()) else { return };
            let inside = document().active_element().is_some_and(|a| frame.contains(Some(&a)));
            if inside {
                return;
            }
            let field = frame.query_selector("[autofocus]").ok().flatten().unwrap_or(frame);
            if let Ok(el) = field.dyn_into::<web_sys::HtmlElement>() {
                let _ = el.focus();
            }
        });
    }

    /// Brings a window to the front.
    fn focus(&self, app: AppId) {
        if self.focused.get_untracked() == Some(app) {
            return;
        }
        let top = self.windows.iter().map(|w| w.z.get_untracked()).max().unwrap_or(0);
        self.win(app).z.set(top + 1);
        self.focused.set(Some(app));
    }

    /// Gives the focus to the frontmost window still showing.
    fn focus_next(&self) {
        let next = self
            .windows
            .iter()
            .filter(|w| w.open.get_untracked() && !w.minimized.get_untracked())
            .max_by_key(|w| w.z.get_untracked())
            .map(|w| w.app);
        self.focused.set(next);
    }

    fn minimize(&self, app: AppId) {
        self.win(app).minimized.set(true);
        self.focus_next();
    }

    fn close(&self, app: AppId) {
        let win = self.win(app);
        win.open.set(false);
        win.minimized.set(false);
        win.caption.set(None);
        win.address.set(app.about().path.to_string());
        self.focus_next();
    }

    fn toggle_full(&self, app: AppId) {
        self.win(app).snap.update(|s| *s = if *s == Snap::Full { Snap::None } else { Snap::Full });
    }

    /// A click on a taskbar button: open, bring forward, or put away.
    fn taskbar_click(&self, app: AppId) {
        let win = self.win(app);
        if win.open.get_untracked() && !win.minimized.get_untracked() && self.focused.get_untracked() == Some(app) {
            self.minimize(app);
        } else {
            self.launch(app);
        }
    }

    fn show_desktop(&self) {
        let showing: Vec<AppId> =
            self.windows.iter().filter(|w| w.open.get_untracked() && !w.minimized.get_untracked()).map(|w| w.app).collect();
        if showing.is_empty() {
            for app in self.put_away.get_value() {
                self.win(app).minimized.set(false);
            }
            self.put_away.set_value(Vec::new());
        } else {
            for &app in &showing {
                self.win(app).minimized.set(true);
            }
            self.put_away.set_value(showing);
        }
        self.focus_next();
    }

    // ---------------- Saving and restoring ----------------

    fn layout(&self) -> SavedLayout {
        SavedLayout {
            windows: self
                .windows
                .iter()
                .map(|w| SavedWindow {
                    app: w.app,
                    // Searches aren't kept: this stays on the device after
                    // signing out, in plain text.
                    address: w.address.with(|a| a.split('?').next().unwrap_or_default().to_string()),
                    open: w.open.get(),
                    minimized: w.minimized.get(),
                    snap: w.snap.get(),
                    rect: w.rect.get(),
                    z: w.z.get(),
                })
                .collect(),
            gadgets: self.gadgets.iter().map(|g| SavedGadget { kind: g.kind, shown: g.shown.get(), spot: g.spot.get() }).collect(),
        }
    }

    fn restore(&self, saved: SavedLayout) {
        let mut windows = saved.windows;
        windows.sort_by_key(|w| w.z);
        // Renumbered from 1, so the order can't creep up over time.
        for (i, s) in windows.into_iter().enumerate() {
            let win = self.win(s.app);
            if AppId::from_path(&s.address) == Some(s.app) {
                win.address.set(s.address);
            }
            win.rect.set(s.rect);
            win.snap.set(s.snap);
            win.minimized.set(s.minimized);
            win.z.set(i as u32 + 1);
            win.open.set(s.open && s.rect.w > 0.0);
        }
        for s in saved.gadgets {
            if let Some(g) = self.gadgets.iter().find(|g| g.kind == s.kind) {
                g.shown.set(s.shown);
                g.spot.set(s.spot);
            }
        }
        self.focus_next();
    }

    /// Everything that needs the browser: the saved layout, the window the
    /// address asks for, the clock, and keeping all of it up to date.
    fn start(&self) {
        let desktop = *self;
        let measure = move || {
            let size = |v: Result<wasm_bindgen::JsValue, _>| v.ok().and_then(|v| v.as_f64());
            if let (Some(w), Some(h)) = (size(window().inner_width()), size(window().inner_height())) {
                desktop.viewport.set((w, h));
            }
            let phone = window().match_media(PHONE).ok().flatten().is_some_and(|m| m.matches());
            if desktop.phone.get_untracked() != phone {
                desktop.phone.set(phone);
            }
        };
        measure();
        let resize = window_event_listener(leptos::ev::resize, move |_| measure());
        on_cleanup(move || resize.remove());

        let saved = storage().and_then(|s| s.get_item(LAYOUT_KEY).ok().flatten());
        if let Some(layout) = saved.and_then(|s| serde_json::from_str(&s).ok()) {
            self.restore(layout);
        }
        // A bookmark or link to one app's address opens that window. The
        // address bar then goes back to "/", because the page is the desktop.
        let location = window().location();
        let address = format!("{}{}", location.pathname().unwrap_or_default(), location.search().unwrap_or_default());
        if self.open(&address)
            && let Ok(history) = window().history()
        {
            let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some("/"));
        }

        let tick = move || desktop.clock.set(Some(ClockTime::now()));
        tick();
        if let Ok(handle) = set_interval_with_handle(tick, std::time::Duration::from_secs(1)) {
            on_cleanup(move || handle.clear());
        }
        spawn_local(async move {
            if let Ok(status) = auth_status().await {
                desktop.username.try_set(status.username);
            }
        });
        self.ready.set(true);
    }
}

/// Where a window of `rect` goes in a desktop of size `(w, h)`.
fn place(rect: Rect, snap: Snap, (w, h): (f64, f64)) -> Rect {
    let half = (w / 2.0).round();
    match snap {
        Snap::Full => Rect { x: 0.0, y: 0.0, w, h },
        Snap::Left => Rect { x: 0.0, y: 0.0, w: half, h },
        Snap::Right => Rect { x: half, y: 0.0, w: w - half, h },
        Snap::None => {
            let (rw, rh) = (rect.w.min(w), rect.h.min(h));
            // Enough of the title bar stays in reach to drag it back.
            Rect { x: rect.x.max(90.0 - rw).min(w - 90.0), y: rect.y.max(0.0).min(h - 36.0), w: rw, h: rh }
        }
    }
}

/// A new window's place: to the right of the desktop icons, each one a step
/// down from the last.
fn first_rect((w, h): (f64, f64), (area_w, area_h): (f64, f64), others: usize) -> Rect {
    let (w, h) = (w.min(area_w - 24.0), h.min(area_h - 24.0));
    let step = (others % 6) as f64 * 30.0;
    Rect { x: (108.0 + step).min(area_w - w - 12.0).max(0.0), y: (20.0 + step).min(area_h - h - 12.0).max(0.0), w, h }
}

/// The new rectangle after dragging an edge or corner by `(dx, dy)`.
/// `edge` says which sides move: (-1, 0) is the left one, (1, 1) the bottom
/// right corner.
fn resize(from: Rect, edge: (i8, i8), (dx, dy): (f64, f64), min: (f64, f64)) -> Rect {
    let mut r = from;
    match edge.0 {
        1 => r.w = (from.w + dx).max(min.0),
        -1 => {
            r.w = (from.w - dx).max(min.0);
            r.x = from.x + from.w - r.w;
        }
        _ => {}
    }
    match edge.1 {
        1 => r.h = (from.h + dy).max(min.1),
        -1 => {
            // The title bar can't go above the top of the screen.
            r.h = (from.h - dy.max(-from.y)).max(min.1);
            r.y = from.y + from.h - r.h;
        }
        _ => {}
    }
    r
}

// ======================================================================
// Components
// ======================================================================

#[component]
pub fn DesktopPage() -> impl IntoView {
    let desktop = Desktop::new();
    provide_context(desktop);
    provide_context(Todos::new());
    let chat = expect_context::<Chat>();
    let messenger = expect_context::<Messenger>();

    Effect::new(move |_| untrack(|| desktop.start()));
    // Messages arrive whether or not their window is open.
    Effect::new(move |_| messenger.start());
    // Saves the layout whenever it changes, but not during a drag.
    Effect::new(move |_| {
        if !desktop.ready.get() || desktop.dragging.get() {
            return;
        }
        if let (Some(storage), Ok(json)) = (storage(), serde_json::to_string(&desktop.layout())) {
            let _ = storage.set_item(LAYOUT_KEY, &json);
        }
    });
    // Looking at the chat clears its "new reply" glow in the taskbar.
    Effect::new(move |_| {
        if chat.unseen.get() && desktop.focused.get() == Some(AppId::Chat) {
            chat.unseen.set(false);
        }
    });

    // A phone always shows an app; there's no desktop to go back to.
    Effect::new(move |_| {
        if desktop.ready.get() && desktop.phone.get() && desktop.focused.get().is_none() {
            untrack(|| {
                desktop.focus_next();
                if desktop.focused.get().is_none() {
                    desktop.launch(AppId::Chat);
                }
            });
        }
    });
    // On a phone, the back button returns to what was showing before. Each
    // step is kept in the history entry, as the address bar always says "/".
    Effect::new(move |_| {
        if !desktop.ready.get() || !desktop.phone.get() {
            return;
        }
        let Some(address) = desktop.focused.get().map(|app| desktop.win(app).address.get()) else { return };
        let Ok(history) = window().history() else { return };
        let shown = history.state().ok().and_then(|s| s.as_string());
        if shown.as_ref() == Some(&address) {
            return;
        }
        let state = wasm_bindgen::JsValue::from_str(&address);
        let _ = match shown {
            Some(_) => history.push_state(&state, ""),
            None => history.replace_state(&state, ""),
        };
    });
    Effect::new(move |_| {
        let back = window_event_listener(leptos::ev::popstate, move |_| {
            let address = window().history().ok().and_then(|h| h.state().ok()).and_then(|s| s.as_string());
            if let Some(address) = address.filter(|_| desktop.phone.get_untracked()) {
                desktop.open(&address);
            }
        });
        on_cleanup(move || back.remove());
    });

    // Links to an app's address open in that app's window. Clicks meant for
    // a new tab, and links elsewhere, are left to the browser.
    let on_click = move |ev: leptos::ev::MouseEvent| {
        if ev.default_prevented() || ev.button() != 0 || ev.meta_key() || ev.ctrl_key() || ev.shift_key() || ev.alt_key() {
            return;
        }
        let link = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|t| t.closest("a[href]").ok().flatten())
            .filter(|a| !a.has_attribute("target") && !a.has_attribute("download"));
        if let Some(href) = link.and_then(|a| a.get_attribute("href"))
            && desktop.open(&href)
        {
            ev.prevent_default();
        }
    };

    let title = move || {
        let unread = match messenger.unread() {
            0 => String::new(),
            n => format!("({n}) "),
        };
        match desktop.focused.get() {
            Some(app) => format!("{unread}{} · Terrarium", desktop.win(app).title()),
            None => format!("{unread}Terrarium"),
        }
    };

    view! {
        <Title text=title />
        <div class="desktop" class:dragging=move || desktop.dragging.get() on:click=on_click>
            <PhoneBar />
            <main class="desktop-area">
                <div class="desktop-surface" on:pointerdown=move |_| desktop.focused.set(None)>
                    <DesktopIcons />
                    <Show when=move || desktop.ready.get() && !desktop.phone.get()>
                        <Gadgets />
                    </Show>
                </div>
                <div class="snap-preview" class:showing=move || desktop.preview.get() != Snap::None style=move || {
                    css_rect(place(Rect::default(), desktop.preview.get(), desktop.area()))
                }></div>
                {desktop
                    .windows
                    .into_iter()
                    .map(|win| view! {
                        <Show when=move || win.open.get()>
                            <WindowFrame win />
                        </Show>
                    })
                    .collect_view()}
            </main>
            <Taskbar />
        </div>
    }
}

fn css_rect(r: Rect) -> String {
    format!("left:{:.0}px;top:{:.0}px;width:{:.0}px;height:{:.0}px", r.x, r.y, r.w, r.h)
}

/// Shortcuts down the left side. A double click opens one, as does a single
/// tap on a touch screen or Enter.
#[component]
fn DesktopIcons() -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let by_touch = StoredValue::new(false);
    view! {
        <nav class="desktop-icons" aria-label="Apps">
            {APPS
                .into_iter()
                .filter(|a| a.pinned())
                .map(|app| {
                    let about = app.about();
                    view! {
                        <button
                            type="button"
                            class="desktop-icon"
                            on:pointerdown=move |ev| by_touch.set_value(ev.pointer_type() != "mouse")
                            on:click=move |ev| {
                                // `detail` is 0 for a key press.
                                if ev.detail() == 0 || by_touch.get_value() {
                                    desktop.launch(app);
                                }
                            }
                            on:dblclick=move |_| desktop.launch(app)
                        >
                            <span class="icon-frame"><span class=format!("nav-icon {}", about.icon) aria-hidden="true"></span><Unread app /></span>
                            <span class="desktop-icon-label">{about.label}</span>
                        </button>
                    }
                })
                .collect_view()}
        </nav>
    }
}

/// How many messages are unread, on the Messages icon.
#[component]
fn Unread(app: AppId) -> impl IntoView {
    let messenger = expect_context::<Messenger>();
    let count = Memo::new(move |_| if app == AppId::Messages { messenger.unread() } else { 0 });
    move || (count.get() > 0).then(|| view! { <Count n=count.get() /> })
}

#[component]
fn AppPage(app: AppId) -> impl IntoView {
    match app {
        AppId::Chat => view! { <ChatPage /> }.into_any(),
        AppId::Messages => view! { <MessagesPage /> }.into_any(),
        AppId::Search => view! { <SearchPage /> }.into_any(),
        AppId::Calendar => view! { <CalendarPage /> }.into_any(),
        AppId::Notes => view! { <NotesPage /> }.into_any(),
        AppId::News => view! { <NewsPage /> }.into_any(),
        AppId::Calculator => view! { <CalculatorPage /> }.into_any(),
        AppId::Radio => view! { <RadioPage /> }.into_any(),
        AppId::Todo => view! { <TodoPage /> }.into_any(),
        AppId::Account => view! { <AccountPage /> }.into_any(),
    }
}

/// A press on the title bar or an edge, until it's let go.
#[derive(Clone, Copy)]
struct Drag {
    from: (f64, f64),
    rect: Rect,
    /// None moves the window; otherwise the sides being dragged.
    edge: Option<(i8, i8)>,
    moved: bool,
}

/// Every edge and corner: (class, which sides move).
const EDGES: [(&str, (i8, i8)); 8] = [
    ("edge-n", (0, -1)),
    ("edge-s", (0, 1)),
    ("edge-w", (-1, 0)),
    ("edge-e", (1, 0)),
    ("edge-nw", (-1, -1)),
    ("edge-ne", (1, -1)),
    ("edge-sw", (-1, 1)),
    ("edge-se", (1, 1)),
];

#[component]
fn WindowFrame(win: Win) -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    provide_context(win);
    let app = win.app;
    let about = app.about();
    let min = about.min;
    let active = move || desktop.focused.get() == Some(app);
    let full = move || win.snap.get() == Snap::Full;
    let title = move || win.title();

    let drag: StoredValue<Option<Drag>> = StoredValue::new(None);

    let press = move |ev: leptos::ev::PointerEvent, edge: Option<(i8, i8)>| {
        if ev.button() != 0 {
            return;
        }
        let on_button = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|t| t.closest(".caption-buttons").ok().flatten().is_some());
        if on_button {
            return;
        }
        // Keeps the drag going when the pointer outruns the window.
        if let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        drag.set_value(Some(Drag {
            from: (ev.client_x() as f64, ev.client_y() as f64),
            rect: untrack(|| desktop.placed(&win)),
            edge,
            moved: false,
        }));
    };

    let drag_to = move |ev: leptos::ev::PointerEvent| {
        let Some(mut d) = drag.get_value() else { return };
        let (area_w, _) = untrack(|| desktop.area());
        let (px, py) = (ev.client_x() as f64, ev.client_y() as f64);
        let (dx, dy) = (px - d.from.0, py - d.from.1);
        if !d.moved {
            if dx.abs().max(dy.abs()) < DRAG_SLOP {
                return;
            }
            d.moved = true;
            desktop.dragging.set(true);
            // Dragging a snapped window pulls it off at its own size, with
            // the pointer at the same spot along the title bar.
            if d.edge.is_none() && win.snap.get_untracked() != Snap::None {
                let own = win.rect.get_untracked();
                let along = (d.from.0 - d.rect.x) / d.rect.w.max(1.0);
                d.rect = Rect { x: d.from.0 - own.w * along, y: d.rect.y, ..own };
                win.snap.set(Snap::None);
            }
        }
        drag.set_value(Some(d));
        match d.edge {
            Some(edge) => win.rect.set(resize(d.rect, edge, (dx, dy), min)),
            None => {
                win.rect.set(Rect { x: d.rect.x + dx, y: (d.rect.y + dy).max(0.0), ..d.rect });
                let snap = if py <= 1.0 {
                    Snap::Full
                } else if px <= 1.0 {
                    Snap::Left
                } else if px >= area_w - 2.0 {
                    Snap::Right
                } else {
                    Snap::None
                };
                if desktop.preview.get_untracked() != snap {
                    desktop.preview.set(snap);
                }
            }
        }
    };

    let release = move |drop: bool| {
        let Some(d) = drag.get_value() else { return };
        drag.set_value(None);
        if !d.moved {
            return;
        }
        let snap = desktop.preview.get_untracked();
        desktop.preview.set(Snap::None);
        if drop && snap != Snap::None {
            // Un-snapping later brings it back to where the drag began.
            win.rect.set(d.rect);
            win.snap.set(snap);
        } else {
            // Keep what's on screen, so a window dropped half out of reach
            // doesn't jump later.
            win.rect.set(untrack(|| desktop.placed(&win)));
        }
        desktop.dragging.set(false);
    };

    view! {
        <section
            class="window app-window"
            class:active=active
            class:snapped=move || win.snap.get() != Snap::None
            class:minimized=move || win.minimized.get()
            id=win.dom_id()
            aria-label=title
            tabindex="-1"
            style=move || format!("{};z-index:{}", css_rect(desktop.placed(&win)), 10 + win.z.get())
            on:pointerdown=move |_| desktop.focus(app)
            on:focusin=move |_| if !win.minimized.get_untracked() { desktop.focus(app) }
        >
            <div
                class="titlebar"
                on:pointerdown=move |ev| press(ev, None)
                on:pointermove=drag_to
                on:pointerup=move |_| release(true)
                on:pointercancel=move |_| release(false)
                on:dblclick=move |ev| {
                    let on_button = event_target::<web_sys::Element>(&ev).closest(".caption-buttons").ok().flatten().is_some();
                    if !on_button {
                        desktop.toggle_full(app);
                    }
                }
            >
                <span class=format!("nav-icon {}", about.icon) aria-hidden="true"></span>
                <span class="title">{title}</span>
                <div class="caption-buttons">
                    <button type="button" class="caption-btn caption-min" title="Minimize" aria-label="Minimize" on:click=move |_| desktop.minimize(app)></button>
                    <button
                        type="button"
                        class="caption-btn caption-max"
                        class:restore=full
                        title=move || if full() { "Restore" } else { "Maximize" }
                        aria-label=move || if full() { "Restore" } else { "Maximize" }
                        on:click=move |_| desktop.toggle_full(app)
                    ></button>
                    <button type="button" class="caption-btn caption-close" title="Close" aria-label="Close" on:click=move |_| desktop.close(app)></button>
                </div>
            </div>
            <div class="window-content">
                <AppPage app />
            </div>
            {EDGES
                .into_iter()
                .map(|(class, edge)| view! {
                    <div
                        class=format!("edge {class}")
                        aria-hidden="true"
                        on:pointerdown=move |ev| press(ev, Some(edge))
                        on:pointermove=drag_to
                        on:pointerup=move |_| release(true)
                        on:pointercancel=move |_| release(false)
                    ></div>
                })
                .collect_view()}
        </section>
    }
}

// ---------------- Phones ----------------

/// The title bar and tabs phones have instead of a taskbar. The tabs are
/// links, so tapping one shows the app's first page.
#[component]
fn PhoneBar() -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let current = move |app: AppId| (desktop.focused.get() == Some(app)).then_some("page");
    view! {
        <header class="phone-bar">
            <div class="titlebar">
                <span class="app-icon" aria-hidden="true"></span>
                <span class="title">"Terrarium"</span>
                <ThemePicker />
            </div>
            <nav class="phone-tabs" aria-label="Apps">
                {APPS
                    .into_iter()
                    .filter(|&a| a != AppId::Account)
                    .map(|app| {
                        let about = app.about();
                        view! {
                            <a class="phone-tab" href=about.path aria-label=about.label aria-current=move || current(app)>
                                <span class=format!("nav-icon {}", about.icon) aria-hidden="true"></span>
                                <Unread app />
                                <span class="phone-tab-label">{about.label}</span>
                            </a>
                        }
                    })
                    .collect_view()}
                <a class="phone-account" href="/account" aria-label="Account and security" aria-current=move || current(AppId::Account)>
                    <span class="account-avatar" aria-hidden="true">
                        {move || desktop.username.with(|n| n.as_ref().and_then(|n| n.chars().next()).map(|c| c.to_uppercase().to_string()))}
                    </span>
                </a>
            </nav>
        </header>
    }
}

// ---------------- Taskbar ----------------

#[component]
fn Taskbar() -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let chat = expect_context::<Chat>();
    let start_open = RwSignal::new(false);
    let start_button: NodeRef<leptos::html::Button> = NodeRef::new();
    let close_start = move || {
        start_open.set(false);
        if let Some(b) = start_button.get_untracked() {
            let _ = b.focus();
        }
    };

    view! {
        <Show when=move || start_open.get()>
            <div class="menu-scrim" on:click=move |_| start_open.set(false)></div>
            <div
                on:keydown=move |ev| if ev.key() == "Escape" { close_start() }
            >
                <StartMenu on_close=move || start_open.set(false) />
            </div>
        </Show>
        <div class="taskbar" role="toolbar" aria-label="Taskbar">
            <button
                type="button"
                class="start-orb"
                node_ref=start_button
                title="Start"
                aria-label="Start"
                aria-haspopup="true"
                aria-expanded=move || start_open.get().to_string()
                on:click=move |_| start_open.update(|o| *o = !*o)
            >
                <svg viewBox="0 0 24 24" aria-hidden="true">
                    <path d="M12 20.5V12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
                    <path d="M12 13C5.6 13 3.4 9.4 3.5 4.8 8.700 4.700 12 7.200 12 13Z" fill="currentColor" />
                    <path d="M12 15.500c0-5 2.800-7.200 8.500-7.200 0 4.600-2.900 7.400-8.500 7.200Z" fill="currentColor" opacity="0.82" />
                </svg>
            </button>
            <div class="task-buttons">
                {desktop
                    .windows
                    .into_iter()
                    .map(|win| {
                        let app = win.app;
                        let about = app.about();
                        let glows = move || app == AppId::Chat && chat.unseen.get();
                        let working = move || app == AppId::Chat && chat.working();
                        let label = move || match (win.open.get(), glows()) {
                            (_, true) => format!("{} (new reply)", win.title()),
                            (true, false) => win.title(),
                            (false, false) => about.label.to_string(),
                        };
                        view! {
                            <button
                                type="button"
                                class="task-btn"
                                class:running=move || win.open.get()
                                class:active=move || win.visible() && desktop.focused.get() == Some(app)
                                class:glows=glows
                                class:working=working
                                // The others show only while they're open.
                                hidden=move || !app.pinned() && !win.open.get()
                                title=label
                                aria-label=label
                                aria-pressed=move || (win.visible() && desktop.focused.get() == Some(app)).to_string()
                                on:click=move |_| desktop.taskbar_click(app)
                            >
                                <span class=format!("nav-icon {}", about.icon) aria-hidden="true"></span>
                                <Unread app />
                            </button>
                        }
                    })
                    .collect_view()}
            </div>
            <div class="tray">
                <ThemePicker up=true />
                // Opens the calendar, where a Windows clock would.
                <button
                    type="button"
                    class="tray-clock"
                    title=move || desktop.clock.with(|c| c.as_ref().map(|c| c.long_date.clone()).unwrap_or_default())
                    on:click=move |_| desktop.launch(AppId::Calendar)
                >
                    {move || desktop.clock.get().map(|c| view! {
                        <span>{c.time}</span>
                        <span class="tray-date">{c.short_date}</span>
                    })}
                </button>
            </div>
            <button type="button" class="show-desktop" title="Show desktop" aria-label="Show desktop" on:click=move |_| desktop.show_desktop()></button>
        </div>
    }
}

#[component]
fn StartMenu(on_close: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let query = RwSignal::new(String::new());
    let field: NodeRef<leptos::html::Input> = NodeRef::new();
    Effect::new(move |_| {
        if let Some(el) = field.get() {
            let _ = el.focus();
        }
    });
    let launch = move |app: AppId| {
        on_close();
        desktop.launch(app);
    };
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let q = query.get_untracked();
        if !q.trim().is_empty() {
            on_close();
            desktop.open(&search::link(&q));
        }
    };

    view! {
        <div class="start-menu" role="dialog" aria-label="Start menu">
            <div class="start-apps">
                {APPS
                    .into_iter()
                    .filter(|a| a.pinned())
                    .map(|app| {
                        let about = app.about();
                        view! {
                            <button type="button" class="start-app" on:click=move |_| launch(app)>
                                <span class=format!("nav-icon {}", about.icon) aria-hidden="true"></span>
                                {about.label}
                            </button>
                        }
                    })
                    .collect_view()}
                <form class="start-search" role="search" on:submit=submit>
                    <input
                        type="search"
                        placeholder="Search the web"
                        aria-label="Search the web"
                        autocomplete="off"
                        node_ref=field
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                    <span class="search-field-icon" aria-hidden="true"></span>
                </form>
            </div>
            <div class="start-side">
                <button type="button" class="start-user" title="Account and security" on:click=move |_| launch(AppId::Account)>
                    <span class="account-avatar" aria-hidden="true">
                        {move || desktop.username.with(|n| n.as_ref().and_then(|n| n.chars().next()).map(|c| c.to_uppercase().to_string()))}
                    </span>
                    <span class="account-name">{move || desktop.username.get().unwrap_or_else(|| "Account".into())}</span>
                </button>
                <div class="start-group" role="group" aria-label="Gadgets">
                    <div class="start-heading">"Gadgets"</div>
                    {desktop
                        .gadgets
                        .into_iter()
                        .map(|g| view! {
                            <label class="start-check">
                                <input type="checkbox" prop:checked=move || g.shown.get() on:change=move |ev| g.shown.set(event_target_checked(&ev)) />
                                {g.kind.label()}
                            </label>
                        })
                        .collect_view()}
                </div>
                <div class="start-foot">
                    // AGPL section 13: people using the app can get its source.
                    <a href=env!("CARGO_PKG_REPOSITORY") target="_blank" rel="noopener" title="Source code (GNU AGPL 3.0)">
                        {concat!("Terrarium v", env!("CARGO_PKG_VERSION"))}
                    </a>
                    <button type="button" class="start-lock" title="Sign out on this device; your password is needed next time" on:click=move |_| lock_now()>
                        "Lock"
                    </button>
                </div>
            </div>
        </div>
    }
}

/// A window for pages outside the desktop, such as signing in.
#[component]
pub fn DialogWindow(children: Children) -> impl IntoView {
    view! {
        <div class="dialog-stage">
            <div class="window active dialog-window">
                <div class="titlebar">
                    <span class="app-icon" aria-hidden="true"></span>
                    <span class="title">"Terrarium"</span>
                    <ThemePicker />
                </div>
                {children()}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_belong_to_apps() {
        assert_eq!(AppId::from_path("/notes/12"), Some(AppId::Notes));
        assert_eq!(AppId::from_path("/search?q=/notes"), Some(AppId::Search));
        assert_eq!(AppId::from_path("/news"), Some(AppId::News));
        assert_eq!(AppId::from_path("/todo"), Some(AppId::Todo));
        assert_eq!(AppId::from_path("/newsletter"), None);
        assert_eq!(AppId::from_path("/"), None);
        assert_eq!(AppId::from_path("//example.com/notes"), None);
        for (i, app) in APPS.into_iter().enumerate() {
            assert_eq!(app as usize, i, "APPS must be in the enum's order");
            assert_eq!(AppId::from_path(app.about().path), Some(app));
        }
    }

    #[test]
    fn windows_stay_in_reach() {
        let area = (1000.0, 700.0);
        let r = Rect { x: 5000.0, y: 900.0, w: 400.0, h: 300.0 };
        let p = place(r, Snap::None, area);
        assert_eq!((p.x, p.y, p.w, p.h), (910.0, 664.0, 400.0, 300.0));
        assert_eq!(place(Rect { x: -900.0, ..r }, Snap::None, area).x, -310.0);
        // Bigger than the desktop: shrinks to fit.
        let big = place(Rect { x: 0.0, y: 0.0, w: 4000.0, h: 4000.0 }, Snap::None, area);
        assert_eq!((big.w, big.h), area);
        let (left, right) = (place(r, Snap::Left, (1001.0, 700.0)), place(r, Snap::Right, (1001.0, 700.0)));
        assert_eq!(left.w + right.w, 1001.0);
        assert_eq!(right.x, left.w);
    }

    #[test]
    fn resizing_keeps_the_other_side_still() {
        let r = Rect { x: 100.0, y: 50.0, w: 400.0, h: 300.0 };
        let min = (300.0, 200.0);
        assert_eq!(resize(r, (1, 1), (20.0, -10.0), min), Rect { w: 420.0, h: 290.0, ..r });
        // From the left past the minimum: the right side stays at 500.
        let left = resize(r, (-1, 0), (250.0, 0.0), min);
        assert_eq!((left.x, left.w), (200.0, 300.0));
        // From the top past the screen's edge: stops there.
        let top = resize(r, (0, -1), (0.0, -200.0), min);
        assert_eq!((top.y, top.h), (0.0, 350.0));
    }
}
