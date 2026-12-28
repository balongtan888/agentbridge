//! Pairing screen: exchange a one-time pairing code (or a device token) for a
//! device token stored in localStorage.

use leptos::prelude::*;

use agentbridge_protocol::*;

use crate::api;
use crate::store::{AppStore, Route};
use crate::ws;

#[component]
pub fn PairPage() -> impl IntoView {
    let store = expect_context::<AppStore>();
    let (code, set_code) = signal(store.pair_code.get_untracked());
    let (name, set_name) = signal("我的手机".to_string());
    let (busy, set_busy) = signal(false);
    let (error, set_error) = signal(Option::<String>::None);
    let (show_token, set_show_token) = signal(false);
    let (token_input, set_token_input) = signal(String::new());

    // Fetch public server info for context (name / version / whether devices exist).
    let server = store.server;
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(info) = api::api_get::<ServerInfo>(None, "/api/v1/server/info").await {
            server.set(Some(info));
        }
    });

    let submit = move |_| {
        if busy.get_untracked() {
            return;
        }
        let code_v = code.get_untracked().trim().to_string();
        if code_v.is_empty() {
            set_error.set(Some("请输入配对码".into()));
            return;
        }
        let name_v = {
            let n = name.get_untracked().trim().to_string();
            if n.is_empty() { "我的手机".to_string() } else { n }
        };
        set_busy.set(true);
        set_error.set(None);
        wasm_bindgen_futures::spawn_local(async move {
            let req = PairRequest { code: code_v, device_name: name_v, device_kind: Some("web".into()) };
            let res = api::api_post::<_, PairResponse>(None, "/api/v1/pair", &req).await;
            set_busy.set(false);
            match res {
                Ok(pair) => {
                    api::storage_set("agentbridge_token", &pair.token);
                    store.me.set(Some(pair.device.clone()));
                    store.server.set(Some(pair.server.clone()));
                    store.token.set(Some(pair.token.clone()));
                    store.route.set(Route::Sessions);
                    ws::start_ws(store);
                    api::refresh_all(store);
                }
                Err(e) => set_error.set(Some(e.message)),
            }
        });
    };

    let use_token = move |_| {
        let t = token_input.get_untracked().trim().to_string();
        if t.is_empty() {
            return;
        }
        api::storage_set("agentbridge_token", &t);
        store.token.set(Some(t));
        store.route.set(Route::Sessions);
        ws::start_ws(store);
        api::refresh_all(store);
    };

    view! {
        <div class="pair-page">
            <div class="pair-card">
                <div class="logo">"AB"</div>
                <h1>"AgentBridge"</h1>
                <p class="sub">"全平台 AI Agent 统一接入与远程控制"</p>
                {move || server.get().map(|s| view! {
                    <p class="muted small">{format!("服务端 {} v{} · 协议 v{}", s.name, s.version, s.protocol_version)}</p>
                })}
                {move || server.get().map(|s| {
                    if s.has_devices {
                        view! { <p class="hint">"此服务器已配对其他设备。输入配对码，或在已配对设备上生成新的配对码。"</p> }.into_any()
                    } else {
                        view! { <p class="hint">"首次使用：服务器启动时会在终端打印配对码与二维码，扫码或在此输入即可。"</p> }.into_any()
                    }
                })}

                <label class="label" for="pair-code">"配对码"</label>
                <input
                    id="pair-code"
                    class="input big mono"
                    placeholder="ABCD-EFGH"
                    autocomplete="off"
                    autocapitalize="characters"
                    spellcheck="false"
                    prop:value=move || code.get()
                    on:input=move |ev| set_code.set(event_target_value(&ev))
                />

                <label class="label" for="pair-name">"设备名称"</label>
                <input
                    id="pair-name"
                    class="input"
                    placeholder="我的手机"
                    prop:value=move || name.get()
                    on:input=move |ev| set_name.set(event_target_value(&ev))
                />

                <button class="btn primary block" disabled=move || busy.get() on:click=submit>
                    {move || if busy.get() { "配对中…" } else { "连接服务器" }}
                </button>

                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}

                <div class="divider"></div>
                <button class="link-btn" on:click=move |_| set_show_token.update(|v| *v = !*v)>
                    "已有设备令牌？直接粘贴令牌"
                </button>
                {move || show_token.get().then(|| view! {
                    <div class="token-entry">
                        <input
                            class="input"
                            type="password"
                            placeholder="粘贴设备令牌（Bearer token）"
                            prop:value=move || token_input.get()
                            on:input=move |ev| set_token_input.set(event_target_value(&ev))
                        />
                        <button class="btn" on:click=use_token>"使用令牌"</button>
                    </div>
                })}

                <p class="footnote">
                    "配对码一次性有效（默认 10 分钟）。设备令牌保存在本机浏览器中，可随时在「设备」页撤销。"
                </p>
            </div>
        </div>
    }
}