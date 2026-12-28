//! Session list page.

use leptos::prelude::*;

use agentbridge_protocol::*;

use crate::api;
use crate::format::{short_time, status_class, status_label};
use crate::store::{AppStore, Route};

#[component]
pub fn SessionsPage() -> impl IntoView {
    let store = expect_context::<AppStore>();
    api::refresh_sessions(store);

    view! {
        <div class="page">
            <div class="page-head">
                <h2>"会话"</h2>
                <div class="row gap">
                    <button class="btn small" on:click=move |_| api::refresh_sessions(store)>"刷新"</button>
                    <button class="btn primary small" on:click=move |_| store.route.set(Route::NewSession)>"+ 新建会话"</button>
                </div>
            </div>

            {move || {
                let list = store.sessions.get();
                if list.is_empty() {
                    view! {
                        <div class="empty">
                            <p>"还没有会话。"</p>
                            <p class="muted">"点击「新建会话」，选择 Agent 和工作目录即可开始。"</p>
                        </div>
                    }
                    .into_any()
                } else {
                    view! {
                        <div class="card-list">
                            <For
                                each=move || store.sessions.get()
                                key=|s| (s.id.clone(), s.status.as_str(), s.updated_at.clone(), s.last_seq, s.live, s.title.clone())
                                children=move |s: SessionView| {
                                    let open_id = s.id.clone();
                                    let del_id = s.id.clone();
                                    let current = store
                                        .current_sub
                                        .get_untracked()
                                        .as_deref()
                                        == Some(s.id.as_str());
                                    let _ = current;
                                    view! {
                                        <div class="card session-card" on:click=move |_| store.route.set(Route::Session(open_id.clone()))>
                                            <div class="card-row">
                                                <span class="title ellipsis">{s.title.clone()}</span>
                                                <span class=format!("badge {}", status_class(s.status))>{status_label(s.status)}</span>
                                            </div>
                                            <div class="meta">
                                                <span class="chip">{s.agent_name.clone()}</span>
                                                {s.model.clone().map(|m| view! { <span class="chip ghost">{m}</span> })}
                                                <span class="mono ellipsis grow">{s.cwd.clone()}</span>
                                            </div>
                                            <div class="card-row foot">
                                                <span class="muted small">
                                                    {format!(
                                                        "{} 条事件 · {} · {}",
                                                        s.last_seq,
                                                        if s.live { "进程在线" } else { "进程未运行" },
                                                        short_time(&s.updated_at)
                                                    )}
                                                </span>
                                                <button
                                                    class="btn danger small"
                                                    on:click={
                                                        let del_id = del_id.clone();
                                                        move |ev: web_sys::MouseEvent| {
                                                            ev.stop_propagation();
                                                            let del_id = del_id.clone();
                                                            wasm_bindgen_futures::spawn_local(async move {
                                                                let token = store.token.get_untracked();
                                                                match api::api_delete::<serde_json::Value>(
                                                                    token.as_deref(),
                                                                    &format!("/api/v1/sessions/{del_id}"),
                                                                )
                                                                .await
                                                                {
                                                                    Ok(_) => {
                                                                        store.notify("会话已删除");
                                                                        api::refresh_sessions(store);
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
        </div>
    }
}