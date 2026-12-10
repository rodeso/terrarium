// Leptos views nest deeply; optimized builds exceed the default limit of 128.
#![recursion_limit = "256"]

pub mod app;
pub mod auth;
pub mod calc;
pub mod calendar;
pub mod calculator;
pub mod chat;
pub mod dates;
pub mod emoji;
pub mod markdown;
pub mod models;
pub mod news;
pub mod notes;
pub mod search;

#[cfg(feature = "ssr")]
pub mod accounts;
#[cfg(feature = "ssr")]
pub mod db;
#[cfg(feature = "ssr")]
pub mod feeds;
#[cfg(feature = "ssr")]
pub mod providers;
#[cfg(feature = "ssr")]
pub mod server;
#[cfg(feature = "ssr")]
pub mod vault;
#[cfg(feature = "ssr")]
pub mod websearch;

/// Browser entry point: attaches interactivity to the server-rendered page.
#[cfg(feature = "hydrate")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
    console_error_panic_hook::set_once();
    leptos::mount::hydrate_body(app::App);
}
