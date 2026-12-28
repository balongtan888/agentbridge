//! AgentBridge web client (Leptos CSR, compiled to WebAssembly).
//!
//! Mobile-first single-page app served by `agentbridge-server` from `apps/web/dist`:
//! pairing, sessions (create / live transcript / approvals / interrupt / stop),
//! git diff, workspace file browser, devices, model providers and usage.

mod api;
mod app;
mod display;
mod format;
mod pages;
mod store;
mod ws;

use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}