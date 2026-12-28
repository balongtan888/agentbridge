//! Model provider configuration page (Model Gateway).

use leptos::prelude::*;

use agentbridge_protocol::*;

use crate::api;
use crate::format::truncate;
use crate::store::AppStore;

const KINDS: [(&str, &str); 7] = [
    ("open_ai", "OpenAI"),
    ("anthropic", "Anthropic"),
    ("gemini", "Google Gemini"),
    ("deep_seek", "DeepSeek"),
    ("qwen", "Qwen (DashScope)"),
    ("open_ai_compatible", "OpenAI 兼容"),
    ("custom", "自定义"),
];

fn kind_from_key(k: &str) -> ProviderKind {
    match k {
        "open_ai" => ProviderKind::OpenAi,
        "anthropic" => ProviderKind::Anthropic,
        "gemini" => ProviderKind::Gemini,
        "deep_seek" => ProviderKind::DeepSeek,
        "qwen" => ProviderKind::Qwen,
        "open_ai_compatible" => ProviderKind::OpenAiCompatible,
        _ => ProviderKind::Custom,
    }
}

fn kind_to_key(k: ProviderKind) -> &'static str {
    match k {
        ProviderKind::OpenAi => "open_ai",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::DeepSeek => "deep_seek",
        ProviderKind::Qwen => "qwen",
        ProviderKind::OpenAiCompatible => "open_ai_compatible",
        ProviderKind::Custom => "custom",
    }
}

#[component]
pub fn ProvidersPage() -> impl IntoView {
    let store = expect_context::<AppStore>();
    api::refresh_providers(store);

    let editing = RwSignal::new(Option::<String>::None);
    let name = RwSignal::new(String::new());
    let kind = RwSignal::new("open_ai_compatible".to_string());
    let base_url = RwSignal::new(String::new());
    let api_key = RwSignal::new(String::new());
    let enabled = RwSignal::new(true);
    let busy = RwSignal::new(false);
    let form_error = RwSignal::new(Option::<String>::None);

    let reset_form = move || {
        editing.set(None);
        name.set(String::new());
        kind.set("open_ai_compatible".into());
        base_url.set(String::new());
        api_key.set(String::new());
        enabled.set(true);
        form_error.set(None);
    };

    let submit = move |_| {
        if busy.get_untracked() {
            return;
        }
        let name_v = name.get_untracked().trim().to_string();
        if name_v.is_empty() {
            form_error.set(Some("请填写供应商名称".into()));
            return;
        }
        let base_v = base_url.get_untracked().trim().to_string();
        let key_v = api_key.get_untracked().trim().to_string();
        let kind_v = kind_from_key(&kind.get_untracked());
        if base_url.get_untracked().trim().is_empty() && kind_v.default_base_url().is_none() {
            form_error.set(Some("该类型需要填写 Base URL".into()));
            return;
        }
        let req = ProviderRequest {
            name: name_v,
            kind: kind_v,
            base_url: if base_v.is_empty() { None } else { Some(base_v) },
            api_key: if key_v.is_empty() { None } else { Some(key_v) },
            models: None,
            enabled: Some(enabled.get_untracked()),
        };
        let editing_id = editing.get_untracked();
        busy.set(true);
        form_error.set(None);
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            let res = match editing_id.as_deref() {
                Some(id) => {
                    api::api_patch::<_, ProviderView>(token.as_deref(), &format!("/api/v1/providers/{id}"), &req).await
                }
                None => api::api_post::<_, ProviderView>(token.as_deref(), "/api/v1/providers", &req).await,
            };
            busy.set(false);
            match res {
                Ok(view) => {
                    store.notify(format!("已保存供应商「{}」", view.name));
                    reset_form();
                    api::refresh_providers(store);
                }
                Err(e) => form_error.set(Some(e.message)),
            }
        });
    };

    view! {
        <div class="page">
            <div class="page-head">
                <h2>"模型供应商"</h2>
                <button class="btn small" on:click=move |_| api::refresh_providers(store)>"刷新"</button>
            </div>
            <p class="hint">
                "在此管理模型 API 配置（密钥经 AES-256-GCM 加密存储，接口只返回掩码提示）。模型网关独立于 Agent CLI 的登录授权。"
            </p>

            <section class="section">
                <div class="section-title">{move || if editing.get().is_some() { "编辑供应商" } else { "添加供应商" }}</div>
                <label class="label">"名称"</label>
                <input
                    class="input"
                    placeholder="例如：公司 OpenAI 代理 / DeepSeek 主力"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
                <label class="label">"类型"</label>
                <div class="kind-grid">
                    {KINDS
                        .iter()
                        .map(|&(key, label)| {
                            let key_click = key.to_string();
                            let key_val = key.to_string();
                            view! {
                                <button
                                    class=move || if kind.get() == key_val { "kind-btn active" } else { "kind-btn" }
                                    on:click=move |_| kind.set(key_click.clone())
                                >{label}</button>
                            }
                        })
                        .collect::<Vec<_>>()}
                </div>
                <label class="label">"Base URL（留空使用官方默认地址）"</label>
                <input
                    class="input mono"
                    placeholder="https://api.example.com/v1"
                    prop:value=move || base_url.get()
                    on:input=move |ev| base_url.set(event_target_value(&ev))
                />
                <label class="label">"API Key"</label>
                <input
                    class="input mono"
                    type="password"
                    placeholder={move || if editing.get().is_some() { "留空表示保持原有密钥不变" } else { "sk-…" }}
                    prop:value=move || api_key.get()
                    on:input=move |ev| api_key.set(event_target_value(&ev))
                />
                <label class="check-row">
                    <input
                        type="checkbox"
                        prop:checked=move || enabled.get()
                        on:change=move |ev| enabled.set(event_target_checked(&ev))
                    />
                    <span>"启用此供应商"</span>
                </label>
                {move || form_error.get().map(|e| view! { <p class="error">{e}</p> })}
                <div class="row gap">
                    <button class="btn primary grow" disabled=move || busy.get() on:click=submit>
                        {move || if busy.get() { "保存中…" } else if editing.get().is_some() { "保存修改" } else { "添加供应商" }}
                    </button>
                    {move || editing.get().is_some().then(|| view! {
                        <button class="btn" on:click=move |_| reset_form()>"取消编辑"</button>
                    })}
                </div>
            </section>

            <section class="section">
                <div class="section-title">"已配置的供应商"</div>
                {move || {
                    let list = store.providers.get();
                    if list.is_empty() {
                        view! { <div class="empty small">"还没有配置模型供应商。"</div> }.into_any()
                    } else {
                        view! {
                            <div class="card-list">
                                <For
                                    each=move || store.providers.get()
                                    key=|p| (p.id.clone(), p.updated_at.clone(), p.enabled, p.models.len(), p.has_api_key, p.name.clone())
                                    children=move |p: ProviderView| {
                                        let id_test = p.id.clone();
                                        let id_models = p.id.clone();
                                        let id_del = p.id.clone();
                                        let id_edit = p.id.clone();
                                        view! {
                                            <div class="card provider-card">
                                                <div class="card-row">
                                                    <span class="title ellipsis">{p.name.clone()}</span>
                                                    {if p.enabled {
                                                        view! { <span class="badge idle">"已启用"</span> }.into_any()
                                                    } else {
                                                        view! { <span class="badge stopped">"已停用"</span> }.into_any()
                                                    }}
                                                </div>
                                                <div class="meta wrap">
                                                    <span class="chip">{p.kind.label()}</span>
                                                    <span class="mono small ellipsis">{p.base_url.clone()}</span>
                                                </div>
                                                <div class="meta wrap">
                                                    {if p.has_api_key {
                                                        view! { <span class="chip ghost">{format!("密钥 {}", p.api_key_hint.clone().unwrap_or_else(|| "已保存".into()))}</span> }.into_any()
                                                    } else {
                                                        view! { <span class="chip ghost">"未设置密钥"</span> }.into_any()
                                                    }}
                                                    <span class="muted small">{format!("{} 个模型", p.models.len())}</span>
                                                </div>
                                                {(!p.models.is_empty()).then(|| {
                                                    let preview: Vec<String> = p.models.iter().take(6).cloned().collect();
                                                    let more = p.models.len().saturating_sub(preview.len());
                                                    view! {
                                                        <div class="model-chips">
                                                            {preview.into_iter().map(|m| view! { <span class="chip tiny mono">{truncate(&m, 28)}</span> }).collect::<Vec<_>>()}
                                                            {(more > 0).then(|| view! { <span class="chip tiny ghost">{format!("+{more}")}</span> })}
                                                        </div>
                                                    }
                                                })}
                                                <div class="row gap wrap mt">
                                                    <button
                                                        class="btn small"
                                                        on:click={
                                                            let id = id_test.clone();
                                                            move |_| {
                                                                let id = id.clone();
                                                                wasm_bindgen_futures::spawn_local(async move {
                                                                    let token = store.token.get_untracked();
                                                                    match api::api_post_empty::<ProviderTestResult>(token.as_deref(), &format!("/api/v1/providers/{id}/test")).await {
                                                                        Ok(r) => {
                                                                            if r.ok {
                                                                                store.notify(format!("连接成功 · {}ms · {} 个模型可用", r.latency_ms, r.models.len()));
                                                                            } else {
                                                                                store.notify(format!("连接失败: {}", r.message));
                                                                            }
                                                                            api::refresh_providers(store);
                                                                        }
                                                                        Err(e) => store.notify(format!("测试失败: {}", e.message)),
                                                                    }
                                                                });
                                                            }
                                                        }
                                                    >"测试连接"</button>
                                                    <button
                                                        class="btn small"
                                                        on:click={
                                                            let id = id_models.clone();
                                                            move |_| {
                                                                let id = id.clone();
                                                                wasm_bindgen_futures::spawn_local(async move {
                                                                    let token = store.token.get_untracked();
                                                                    match api::api_get::<serde_json::Value>(token.as_deref(), &format!("/api/v1/providers/{id}/models")).await {
                                                                        Ok(v) => {
                                                                            let models: Vec<String> = v["models"]
                                                                                .as_array()
                                                                                .map(|a| a.iter().filter_map(|m| m.as_str().map(String::from)).collect())
                                                                                .unwrap_or_default();
                                                                            store.notify(format!("{} 个模型: {}", models.len(), truncate(&models.join(", "), 160)));
                                                                        }
                                                                        Err(e) => store.notify(format!("拉取模型失败: {}", e.message)),
                                                                    }
                                                                });
                                                            }
                                                        }
                                                    >"模型列表"</button>
                                                    <button
                                                        class="btn small"
                                                        on:click={
                                                            let id = id_edit.clone();
                                                            move |_| {
                                                                if let Some(found) = store.providers.get_untracked().into_iter().find(|x| x.id == id) {
                                                                    editing.set(Some(found.id.clone()));
                                                                    name.set(found.name.clone());
                                                                    kind.set(kind_to_key(found.kind).to_string());
                                                                    base_url.set(found.base_url.clone());
                                                                    api_key.set(String::new());
                                                                    enabled.set(found.enabled);
                                                                    form_error.set(None);
                                                                }
                                                            }
                                                        }
                                                    >"编辑"</button>
                                                    <button
                                                        class="btn danger small"
                                                        on:click={
                                                            let id = id_del.clone();
                                                            move |_| {
                                                                let id = id.clone();
                                                                wasm_bindgen_futures::spawn_local(async move {
                                                                    let token = store.token.get_untracked();
                                                                    match api::api_delete::<serde_json::Value>(token.as_deref(), &format!("/api/v1/providers/{id}")).await {
                                                                        Ok(_) => {
                                                                            store.notify("供应商已删除");
                                                                            api::refresh_providers(store);
                                                                        }
                                                                        Err(e) => store.notify(format!("删除失败: {}", e.message)),
                                                                    }
                                                                });
                                                            }
                                                        }
                                                    >"删除"</button>
                                                </div>
                                            </div>
                                        }
                                    }
                                />
                            </div>
                        }
                        .into_any()
                    }
                }}
            </section>
        </div>
    }
}