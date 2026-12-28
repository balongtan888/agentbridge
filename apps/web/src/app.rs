//! Root component: pairing vs. authenticated shell with bottom tab navigation.

use leptos::prelude::*;

use crate::api;
use crate::store::{AppStore, Route};
use crate::ws;

#[component]
pub fn App() -> impl IntoView {
    let store = AppStore::new();
    provide_context(store);

    // Prefill the pairing code when opened from a QR / link: `/?pair=ABCD-EFGH`.
    store.pair_code.set(api::query_param("pair").unwrap_or_default());

    // Restore the device token from localStorage.
    if let Some(tok) = api::storage_get("agentbridge_token") {
        store.token.set(Some(tok));
    }
    if store.token.get_untracked().is_some() {
        ws::start_ws(store);
        api::refresh_all(store);
    }

    view! {
        <div class="app">
            {move || {
                if store.token.get().is_some() {
                    view! { <Shell /> }.into_any()
                } else {
                    view! { <crate::pages::pair::PairPage /> }.into_any()
                }
            }}
        </div>
    }
}

#[component]
fn Shell() -> impl IntoView {
    let store = expect_context::<AppStore>();
    api::refresh_all(store);

    view! {
        <div class="shell">
            <header class="topbar">
                <div class="brand">
                    <span class="brand-mark">"AB"</span>
                    <span>"AgentBridge"</span>
                </div>
                <div class="conn">
                    {move || {
                        if store.ws_connected.get() {
                            view! { <span class="conn-ok"><span class="dot"></span>"实时在线"</span> }.into_any()
                        } else if store.ws_connecting.get() {
                            view! { <span class="conn-wait">"连接中…"</span> }.into_any()
                        } else {
                            view! {
                                <button class="conn-off" on:click=move |_| ws::ws_reconnect(store)>"● 离线 · 点击重连"</button>
                            }
                            .into_any()
                        }
                    }}
                </div>
            </header>

            {move || store.toast.get().map(|msg| view! {
                <div class="toast">
                    <span class="grow">{msg}</span>
                    <button class="toast-close" on:click=move |_| store.toast.set(None)>"×"</button>
                </div>
            })}

            <main class="content">
                {move || match store.route.get() {
                    Route::Sessions => view! { <crate::pages::sessions::SessionsPage /> }.into_any(),
                    Route::NewSession => view! { <crate::pages::new_session::NewSessionPage /> }.into_any(),
                    Route::Session(id) => view! { <crate::pages::session_detail::SessionDetailPage session_id=id /> }.into_any(),
                    Route::Devices => view! { <crate::pages::devices::DevicesPage /> }.into_any(),
                    Route::Providers => view! { <crate::pages::providers::ProvidersPage /> }.into_any(),
                    Route::Usage => view! { <crate::pages::usage::UsagePage /> }.into_any(),
                }}
            </main>

            <nav class="tabbar">
                {tab_button(store, Route::Sessions, "会话")}
                {tab_button(store, Route::NewSession, "新建")}
                {tab_button(store, Route::Devices, "设备")}
                {tab_button(store, Route::Providers, "模型")}
                {tab_button(store, Route::Usage, "用量")}
            </nav>
        </div>
    }
}

fn tab_button(store: AppStore, route: Route, label: &'static str) -> AnyView {
    let active = route.clone();
    view! {
        <button
            class=move || if store.route.get() == active { "nav-btn active" } else { "nav-btn" }
            on:click=move |_| store.route.set(route.clone())
        >
            {label}
        </button>
    }
    .into_any()
}