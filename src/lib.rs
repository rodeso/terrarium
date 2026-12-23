// Leptos views nest deeply; optimized builds exceed the default limit of 128.
#![recursion_limit = "256"]

pub mod app;
pub mod auth;
pub mod calc;
pub mod calendar;
pub mod calculator;
pub mod chat;
pub mod dates;
pub mod desktop;
pub mod e2ee;
pub mod emoji;
pub mod engine;
pub mod gadgets;
pub mod markdown;
pub mod messages;
pub mod recall;
pub mod messaging;
pub mod messenger;
pub mod models;
pub mod news;
pub mod notes;
pub mod radio;
pub mod search;
pub mod todos;
pub mod vault;

#[cfg(feature = "ssr")]
pub mod accounts;
#[cfg(feature = "ssr")]
pub mod db;
#[cfg(feature = "ssr")]
pub mod feeds;
#[cfg(feature = "ssr")]
pub mod providers;
#[cfg(feature = "ssr")]
pub mod relay;
#[cfg(feature = "ssr")]
pub mod server;
#[cfg(feature = "ssr")]
pub mod stations;
#[cfg(feature = "ssr")]
pub mod websearch;

/// Browser entry point: attaches interactivity to the server-rendered page.
#[cfg(feature = "hydrate")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
    console_error_panic_hook::set_once();
    leptos::mount::hydrate_body(app::App);
}
