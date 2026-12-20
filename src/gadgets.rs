//! Desktop gadgets: a clock, a small calendar, the to-do list and a remote
//! for the radio. Each can
//! be dragged anywhere on the desktop, closed, and brought back from the
//! Start menu.

use crate::calendar::{Event, list_events};
use crate::dates::{Date, WEEKDAYS};
use crate::desktop::{Changes, DRAG_SLOP, Desktop};
use crate::radio::RadioGadget;
use crate::todos::TodoList;
use leptos::html;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use wasm_bindgen::JsCast;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GadgetKind {
    Clock,
    Calendar,
    Todo,
    Radio,
}

impl GadgetKind {
    pub const ALL: [GadgetKind; 4] = [GadgetKind::Clock, GadgetKind::Calendar, GadgetKind::Todo, GadgetKind::Radio];

    pub fn label(self) -> &'static str {
        match self {
            GadgetKind::Clock => "Clock",
            GadgetKind::Calendar => "Calendar",
            GadgetKind::Todo => "To-do list",
            GadgetKind::Radio => "Radio",
        }
    }

    fn class(self) -> &'static str {
        match self {
            GadgetKind::Clock => "gadget gadget-clock",
            GadgetKind::Calendar => "gadget gadget-calendar",
            GadgetKind::Todo => "gadget gadget-todo",
            GadgetKind::Radio => "gadget gadget-radio",
        }
    }
}

/// Where a gadget was dropped, measured from the nearer side so it stays
/// put there when the browser window changes width.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedSpot {
    from_right: bool,
    x: f64,
    y: f64,
}

impl SavedSpot {
    /// For a gadget `w` wide at `(x, y)` on a desktop `area_w` wide.
    fn new((x, y): (f64, f64), w: f64, area_w: f64) -> Self {
        let right = area_w - x - w;
        let (from_right, side) = if right < x { (true, right) } else { (false, x) };
        Self { from_right, x: side.max(0.0), y: y.max(0.0) }
    }

    fn css(&self) -> String {
        let (side, other) = if self.from_right { ("right", "left") } else { ("left", "right") };
        // `min` keeps it in reach on a smaller screen.
        format!("{side}:min({:.0}px, calc(100% - 80px));{other}:auto;top:min({:.0}px, calc(100% - 60px))", self.x, self.y)
    }
}

#[derive(Clone, Copy)]
pub struct Gadget {
    pub kind: GadgetKind,
    pub shown: RwSignal<bool>,
    /// None until it's moved: the stylesheet's place for it.
    pub spot: RwSignal<Option<SavedSpot>>,
}

impl Gadget {
    pub fn new(kind: GadgetKind) -> Self {
        Self { kind, shown: RwSignal::new(true), spot: RwSignal::new(None) }
    }
}

#[component]
pub fn Gadgets() -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    view! {
        <div class="gadgets">
            {desktop
                .gadgets
                .into_iter()
                .map(|gadget| view! {
                    <Show when=move || gadget.shown.get()>
                        <GadgetFrame gadget />
                    </Show>
                })
                .collect_view()}
        </div>
    }
}

#[derive(Clone, Copy)]
struct Drag {
    from: (f64, f64),
    /// The gadget's corner when the press began, within the desktop.
    corner: (f64, f64),
    moved: bool,
}

#[component]
fn GadgetFrame(gadget: Gadget) -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let frame: NodeRef<html::Section> = NodeRef::new();
    let drag: StoredValue<Option<Drag>> = StoredValue::new(None);

    let press = move |ev: leptos::ev::PointerEvent| {
        // Its buttons and fields still work normally.
        let on_control = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|t| t.closest("button, input, a, label").ok().flatten().is_some());
        let Some(el) = frame.get_untracked() else { return };
        if ev.button() != 0 || on_control {
            return;
        }
        // Captured from the start: a quick flick leaves a small gadget at once.
        let _ = el.set_pointer_capture(ev.pointer_id());
        drag.set_value(Some(Drag {
            from: (ev.client_x() as f64, ev.client_y() as f64),
            corner: (el.offset_left() as f64, el.offset_top() as f64),
            moved: false,
        }));
    };
    let drag_to = move |ev: leptos::ev::PointerEvent| {
        let (Some(mut d), Some(el)) = (drag.get_value(), frame.get_untracked()) else { return };
        let (dx, dy) = (ev.client_x() as f64 - d.from.0, ev.client_y() as f64 - d.from.1);
        if !d.moved {
            if dx.abs().max(dy.abs()) < DRAG_SLOP {
                return;
            }
            d.moved = true;
            drag.set_value(Some(d));
            desktop.dragging.set(true);
        }
        let Some(area) = el.offset_parent() else { return };
        gadget.spot.set(Some(SavedSpot::new((d.corner.0 + dx, d.corner.1 + dy), el.offset_width() as f64, area.client_width() as f64)));
    };
    let release = move |_| {
        if drag.get_value().is_some_and(|d| d.moved) {
            desktop.dragging.set(false);
        }
        drag.set_value(None);
    };

    view! {
        <section
            class=gadget.kind.class()
            aria-label=gadget.kind.label()
            node_ref=frame
            style=move || gadget.spot.get().map(|s| s.css()).unwrap_or_default()
            on:pointerdown=press
            on:pointermove=drag_to
            on:pointerup=release
            on:pointercancel=release
        >
            {match gadget.kind {
                GadgetKind::Clock => view! { <ClockGadget /> }.into_any(),
                GadgetKind::Calendar => view! { <CalendarGadget /> }.into_any(),
                GadgetKind::Todo => view! { <TodoList /> }.into_any(),
                GadgetKind::Radio => view! { <RadioGadget /> }.into_any(),
            }}
            <button
                type="button"
                class="gadget-close"
                title="Close (bring it back from the Start menu)"
                aria-label=format!("Close {}", gadget.kind.label())
                on:click=move |_| gadget.shown.set(false)
            >
                "×"
            </button>
        </section>
    }
}

// ---------------- Clock ----------------

#[component]
fn ClockGadget() -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let (hour, minute, second) = (
        move || desktop.clock.with(|c| c.as_ref().map_or(0.0, |c| (c.hour % 12) as f64 * 30.0 + c.minute as f64 / 2.0)),
        move || desktop.clock.with(|c| c.as_ref().map_or(0.0, |c| c.minute as f64 * 6.0 + c.second as f64 / 10.0)),
        move || desktop.clock.with(|c| c.as_ref().map_or(0.0, |c| c.second as f64 * 6.0)),
    );
    let turn = |angle: f64| format!("rotate({angle:.1} 70 70)");
    view! {
        <svg class="clock-face" viewBox="0 0 140 140" role="img" aria-label=move || desktop.clock.with(|c| c.as_ref().map(|c| c.time.clone()))>
            <defs>
                <linearGradient id="clock-rim" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0" class="rim-top" />
                    <stop offset="1" class="rim-bottom" />
                </linearGradient>
                <radialGradient id="clock-dial" cx="0.5" cy="1.05" r="1.05">
                    <stop offset="0" class="dial-glow" />
                    <stop offset="0.6" class="dial-mid" />
                    <stop offset="1" class="dial-edge" />
                </radialGradient>
                <linearGradient id="clock-gloss" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0" stop-color="#fff" stop-opacity="0.75" />
                    <stop offset="1" stop-color="#fff" stop-opacity="0.05" />
                </linearGradient>
            </defs>
            <circle cx="70" cy="70" r="66" fill="url(#clock-rim)" />
            <circle cx="70" cy="70" r="58" fill="url(#clock-dial)" class="dial" />
            {(0..12)
                .map(|i| {
                    let long = i % 3 == 0;
                    view! {
                        <line
                            class="tick-mark"
                            x1="70"
                            x2="70"
                            y1="18"
                            y2=if long { "28" } else { "23" }
                            stroke-width=if long { "3" } else { "1.5" }
                            transform=format!("rotate({} 70 70)", i * 30)
                        />
                    }
                })
                .collect_view()}
            <line class="hand" x1="70" y1="76" x2="70" y2="40" stroke-width="5" transform=move || turn(hour()) />
            <line class="hand" x1="70" y1="78" x2="70" y2="25" stroke-width="3.2" transform=move || turn(minute()) />
            <line class="second-hand" x1="70" y1="82" x2="70" y2="21" stroke-width="1.4" transform=move || turn(second()) />
            <circle cx="70" cy="70" r="4" class="hub" />
            // Light falling on the glass
            <path d="M16 60 A56 56 0 0 1 124 60 Q98 48 70 52 Q40 56 16 60Z" fill="url(#clock-gloss)" />
        </svg>
    }
}

// ---------------- Calendar ----------------

/// Events listed under the month.
const MAX_TODAY: usize = 2;

#[component]
fn CalendarGadget() -> impl IntoView {
    let desktop = expect_context::<Desktop>();
    let changes = expect_context::<Changes>();
    // Months away from the current one.
    let offset = RwSignal::new(0i32);
    let shown = Memo::new(move |_| desktop.today.get().map(|t| t.first_of_month().add_months(offset.get())));

    let events = LocalResource::new(move || {
        let (month, _) = (shown.get(), changes.events.get());
        async move {
            let Some(month) = month else { return Vec::new() };
            let grid = month.month_grid();
            list_events(grid[0].to_string(), grid[41].to_string()).await.unwrap_or_default()
        }
    });
    // Kept apart, so paging through months doesn't change today's list.
    let todays = LocalResource::new(move || {
        let (today, _) = (desktop.today.get(), changes.events.get());
        async move {
            let Some(today) = today.map(|t| t.to_string()) else { return Vec::new() };
            list_events(today.clone(), today).await.unwrap_or_default()
        }
    });

    let day = move |d: Date, month: Date, today: Option<Date>, busy: bool| {
        view! {
            <a
                class="mini-day"
                class:other-month=d.month != month.month
                class:today=Some(d) == today
                class:busy=busy
                href=format!("/calendar/{d}")
                aria-label=if busy { format!("{}, has events", d.long()) } else { d.long() }
            >
                {d.day}
            </a>
        }
    };

    view! {
        <div class="mini-calendar">
            <div class="mini-head">
                <button type="button" class="mini-nav" title="Previous month" aria-label="Previous month" on:click=move |_| offset.update(|o| *o -= 1)>"‹"</button>
                <button type="button" class="mini-title" title="Back to this month" on:click=move |_| offset.set(0)>
                    {move || shown.get().map(|d| d.month_title())}
                </button>
                <button type="button" class="mini-nav" title="Next month" aria-label="Next month" on:click=move |_| offset.update(|o| *o += 1)>"›"</button>
            </div>
            <div class="mini-grid mini-weekdays" aria-hidden="true">
                {WEEKDAYS.iter().map(|w| view! { <span>{&w[..1]}</span> }).collect_view()}
            </div>
            <div class="mini-grid">
                {move || {
                    let today = desktop.today.get();
                    // Days show at once; the dots follow when events arrive.
                    let busy: HashSet<String> = events.get().unwrap_or_default().into_iter().map(|e| e.date).collect();
                    shown.get().map(|month| {
                        month.month_grid().into_iter().map(|d| day(d, month, today, busy.contains(&d.to_string()))).collect_view()
                    })
                }}
            </div>
            {move || {
                let list = todays.get().unwrap_or_default();
                let more = list.len().saturating_sub(MAX_TODAY);
                (!list.is_empty()).then(|| view! {
                    <ul class="mini-today" aria-label="Today">
                        {list.into_iter().take(MAX_TODAY).map(|e: Event| view! {
                            <li>
                                <a href=format!("/calendar/{}", e.date)>
                                    <b>{e.start_time.clone().unwrap_or_else(|| "All day".into())}</b>
                                    <span>{e.title}</span>
                                </a>
                            </li>
                        }).collect_view()}
                        {(more > 0).then(|| view! { <li class="mini-more">{format!("and {more} more today")}</li> })}
                    </ul>
                })
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::SavedSpot;

    #[test]
    fn gadgets_hold_on_to_the_nearer_side() {
        let right = SavedSpot::new((1040.0, 20.0), 200.0, 1280.0);
        assert!(right.from_right && right.x == 40.0);
        let left = SavedSpot::new((30.0, -5.0), 200.0, 1280.0);
        assert!(!left.from_right && left.x == 30.0 && left.y == 0.0);
    }
}
