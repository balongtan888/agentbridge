//! Session detail: live transcript, approvals, composer, file browser and git diff.

use leptos::prelude::*;

use agentbridge_protocol::*;

use crate::api;
use crate::display::{build_items, last_usage, pending_approvals, Item};
use crate::format::*;
use crate::store::{AppStore, Route};
use crate::ws;

#[component]
pub fn SessionDetailPage(session_id: String) -> impl IntoView {
    let store = expect_context::<AppStore>();
    let sid = session_id;

    // --- subscription lifecycle -------------------------------------------------
    store.events.set(Vec::new());
    store.detail.set(None);
    store.current_sub.set(Some(sid.clone()));

    {
        let sid = sid.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            if let Ok(s) = api::api_get::<SessionView>(token.as_deref(), &format!("/api/v1/sessions/{sid}")).await {
                if store.current_sub.get_untracked().as_deref() == Some(sid.as_str()) {
                    store.detail.set(Some(s));
                }
            }
            if let Ok(page) =
                api::api_get::<EventPage>(token.as_deref(), &format!("/api/v1/sessions/{sid}/events?since_seq=0&limit=2000")).await
            {
                if store.current_sub.get_untracked().as_deref() == Some(sid.as_str()) {
                    store.merge_events(page.events);
                }
            }
        });
    }
    if store.ws_connected.get_untracked() {
        ws::subscribe_session(&sid);
    } else {
        ws::start_ws(store);
    }

    let sid_cleanup = sid.clone();
    on_cleanup(move || {
        if store.current_sub.get_untracked().as_deref() == Some(sid_cleanup.as_str()) {
            store.current_sub.set(None);
            store.events.set(Vec::new());
            store.detail.set(None);
        }
    });

    let tab = RwSignal::new(0u8);
    let draft = RwSignal::new(String::new());
    let busy = RwSignal::new(false);

    // --- header -----------------------------------------------------------------
    let sid_header = sid.clone();
    let header = move || {
        let sid = sid_header.clone();
        store.detail.get().map(move |s| {
            let sid_stop = sid.clone();
            let sid_int = sid.clone();
            view! {
                <div class="detail-head">
                    <div class="card-row">
                        <button class="link-btn" on:click=move |_| store.route.set(Route::Sessions)>"← 会话列表"</button>
                        <span class=format!("badge {}", status_class(s.status))>{status_label(s.status)}</span>
                    </div>
                    <h2 class="ellipsis">{s.title.clone()}</h2>
                    <div class="meta wrap">
                        <span class="chip">{s.agent_name.clone()}</span>
                        {s.model.clone().map(|m| view! { <span class="chip ghost">{m}</span> })}
                        <span class="mono small ellipsis">{s.cwd.clone()}</span>
                    </div>
                    {s.error.clone().map(|e| view! { <div class="error-box">{e}</div> })}
                    <div class="row gap actions">
                        <button class="btn small" disabled=move || busy.get() on:click=move |_| stop_session(store, sid_stop.clone(), busy)>
                            {move || if busy.get() { "停止中…" } else { "停止进程" }}
                        </button>
                        <button class="btn warn small" on:click=move |_| interrupt_session(store, sid_int.clone())>"中断回合"</button>
                    </div>
                </div>
            }
        })
    };

    // --- conversation tab ---------------------------------------------------------
    let sid_conv = sid.clone();
    let conversation = move || {
        let sid_composer = sid_conv.clone();
        let sid_pending = sid_conv.clone();
        view! {
            <div class="conversation">
                <div class="timeline">
                    {move || {
                        let events = store.events.get();
                        if events.is_empty() {
                            view! { <div class="empty small">"暂无消息。在下方输入指令开始对话。"</div> }.into_any()
                        } else {
                            view! {
                                <For
                                    each=move || build_items(&store.events.get())
                                    key=|it| it.key()
                                    children=render_item
                                />
                            }
                            .into_any()
                        }
                    }}
                </div>

                {move || {
                    let pending = pending_approvals(&store.events.get());
                    if pending.is_empty() {
                        return None;
                    }
                    let sid_p = sid_pending.clone();
                    Some(view! {
                        <div class="approval-bar">
                            <div class="approval-bar-title">"⚠ 等待你的审批"</div>
                            {pending
                                .into_iter()
                                .map(|(rid, kind, title, detail)| {
                                    let sid_allow = sid_p.clone();
                                    let rid_allow = rid.clone();
                                    let sid_deny = sid_p.clone();
                                    let rid_deny = rid.clone();
                                    view! {
                                        <div class="approval-item">
                                            <div class="approval-head">
                                                <span class="chip">{approval_kind_label(kind)}</span>
                                                <span class="title ellipsis">{title.clone()}</span>
                                            </div>
                                            {detail.map(|d| view! { <pre class="tool-detail">{truncate(&d, 1200)}</pre> })}
                                            <div class="row gap">
                                                <button
                                                    class="btn primary small"
                                                    on:click=move |_| {
                                                        if !ws::ws_approval(&sid_allow, &rid_allow, "allow") {
                                                            store.notify("实时连接不可用，请点击顶部「重连」后重试");
                                                        }
                                                    }
                                                >"允许"</button>
                                                <button
                                                    class="btn danger small"
                                                    on:click=move |_| {
                                                        if !ws::ws_approval(&sid_deny, &rid_deny, "deny") {
                                                            store.notify("实时连接不可用，请点击顶部「重连」后重试");
                                                        }
                                                    }
                                                >"拒绝"</button>
                                            </div>
                                        </div>
                                    }
                                })
                                .collect::<Vec<_>>()}
                        </div>
                    })
                }}

                <div class="composer">
                    {move || {
                        last_usage(&store.events.get()).map(|(i, o, c)| {
                            let mut parts: Vec<String> = Vec::new();
                            if let Some(i) = i {
                                parts.push(format!("输入 {}", token_count(i)));
                            }
                            if let Some(o) = o {
                                parts.push(format!("输出 {}", token_count(o)));
                            }
                            if let Some(c) = c {
                                parts.push(usd(c));
                            }
                            view! { <div class="usage-line">{format!("最近一次用量：{}", parts.join(" · "))}</div> }
                        })
                    }}
                    <textarea
                        class="composer-input"
                        rows="3"
                        placeholder="给 Agent 发送消息…（Enter 发送，Shift+Enter 换行）"
                        prop:value=move || draft.get()
                        on:input=move |ev| draft.set(event_target_value(&ev))
                        on:keydown={
                            let sid_kd = sid_composer.clone();
                            move |ev: web_sys::KeyboardEvent| {
                                if ev.key() == "Enter" && !ev.shift_key() {
                                    ev.prevent_default();
                                    send_now(store, sid_kd.clone(), draft);
                                }
                            }
                        }
                    ></textarea>
                    <button
                        class="btn primary block"
                        disabled=move || draft.get().trim().is_empty()
                        on:click=move |_| send_now(store, sid_composer.clone(), draft)
                    >"发送"</button>
                </div>
            </div>
        }
    };

    let sid_tab = sid.clone();

    view! {
        <div class="page detail">
            {header}
            <div class="subtabs">
                <button class=move || if tab.get() == 0 { "subtab active" } else { "subtab" } on:click=move |_| tab.set(0)>"对话"</button>
                <button class=move || if tab.get() == 1 { "subtab active" } else { "subtab" } on:click=move |_| tab.set(1)>"文件"</button>
                <button class=move || if tab.get() == 2 { "subtab active" } else { "subtab" } on:click=move |_| tab.set(2)>"Git Diff"</button>
            </div>
            {move || match tab.get() {
                0 => conversation().into_any(),
                1 => view! { <FilesTab session_id=sid_tab.clone()/> }.into_any(),
                _ => view! { <DiffTab session_id=sid_tab.clone()/> }.into_any(),
            }}
        </div>
    }
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn send_now(store: AppStore, sid: String, draft: RwSignal<String>) {
    let text = draft.get_untracked().trim().to_string();
    if text.is_empty() {
        return;
    }
    if ws::ws_send_text(&sid, &text) {
        draft.set(String::new());
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let token = store.token.get_untracked();
        let req = SendMessageRequest { text };
        match api::api_post::<_, serde_json::Value>(token.as_deref(), &format!("/api/v1/sessions/{sid}/messages"), &req).await {
            Ok(_) => draft.set(String::new()),
            Err(e) => store.notify(format!("发送失败: {}", e.message)),
        }
    });
}

fn stop_session(store: AppStore, sid: String, busy: RwSignal<bool>) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    wasm_bindgen_futures::spawn_local(async move {
        let token = store.token.get_untracked();
        match api::api_post_empty::<SessionView>(token.as_deref(), &format!("/api/v1/sessions/{sid}/stop")).await {
            Ok(view) => {
                busy.set(false);
                store.upsert_session(view.clone());
                store.detail.set(Some(view));
                store.notify("会话已停止（发送新消息会自动恢复）");
            }
            Err(e) => {
                busy.set(false);
                store.notify(format!("停止失败: {}", e.message));
            }
        }
    });
}

fn interrupt_session(store: AppStore, sid: String) {
    wasm_bindgen_futures::spawn_local(async move {
        let token = store.token.get_untracked();
        match api::api_post_empty::<serde_json::Value>(token.as_deref(), &format!("/api/v1/sessions/{sid}/interrupt")).await {
            Ok(_) => store.notify("已请求中断当前回合"),
            Err(e) => store.notify(format!("中断失败: {}", e.message)),
        }
    });
}

// ---------------------------------------------------------------------------
// Transcript rendering
// ---------------------------------------------------------------------------

fn render_item(item: Item) -> AnyView {
    match item {
        Item::User { text, .. } => view! { <div class="msg user">{text}</div> }.into_any(),
        Item::Assistant { text, .. } => view! { <div class="msg assistant">{text}</div> }.into_any(),
        Item::Reasoning { text, .. } => view! {
            <details class="msg reasoning">
                <summary>"思考过程"</summary>
                <pre>{text}</pre>
            </details>
        }
        .into_any(),
        Item::Plan { steps, .. } => view! {
            <div class="msg plan">
                <div class="plan-title">"计划"</div>
                {steps
                    .into_iter()
                    .map(|s| {
                        view! {
                            <div class="plan-step">
                                <span>{s.step}</span>
                                {s.status.map(|st| view! { <span class="chip ghost">{st}</span> })}
                            </div>
                        }
                    })
                    .collect::<Vec<_>>()}
            </div>
        }
        .into_any(),
        Item::Tool { name, title, detail, status, output, .. } => view! {
            <div class=format!("msg tool {}", tool_status_class(status))>
                <div class="tool-head">
                    <span class="tool-name">{name}</span>
                    <span class="tool-title ellipsis">{title}</span>
                    <span class="tool-status">{tool_status_label(status)}</span>
                </div>
                {detail.map(|d| view! { <pre class="tool-detail">{truncate(&d, 2000)}</pre> })}
                {output.map(|o| view! { <pre class="tool-output">{truncate(&o, 4000)}</pre> })}
            </div>
        }
        .into_any(),
        Item::Approval { kind, title, detail, resolved, .. } => {
            let (cls, label) = match resolved.as_deref() {
                None => ("pending", "待审批"),
                Some("allow") => ("allowed", "已允许"),
                Some("deny") => ("denied", "已拒绝"),
                Some("cancel") => ("denied", "已取消"),
                Some(_) => ("expired", "已失效"),
            };
            view! {
                <div class=format!("msg approval {cls}")>
                    <div class="approval-head">
                        <span class="chip">{approval_kind_label(kind)}</span>
                        <span class="title ellipsis">{title}</span>
                        <span class="tool-status">{label}</span>
                    </div>
                    {detail.map(|d| view! { <pre class="tool-detail">{truncate(&d, 1500)}</pre> })}
                </div>
            }
            .into_any()
        }
        Item::FileChange { path, change, diff, .. } => view! {
            <div class="msg filechange">
                <div class="tool-head">
                    <span class="tool-name">{change}</span>
                    <span class="tool-title mono ellipsis">{path}</span>
                </div>
                {diff.map(|d| view! { <pre class="tool-output">{truncate(&d, 3000)}</pre> })}
            </div>
        }
        .into_any(),
        Item::Notice { text, .. } => view! { <div class="msg notice">{text}</div> }.into_any(),
        Item::Error { text, .. } => view! { <div class="msg error-msg">{text}</div> }.into_any(),
        Item::TurnEnd { status, error, .. } => {
            let label = match status.as_str() {
                "completed" => "回合完成",
                "interrupted" => "回合已中断",
                "failed" => "回合失败",
                "max_tokens" => "达到最大输出",
                other => other,
            };
            view! {
                <div class="turn-end">
                    <span>{label}</span>
                    {error.map(|e| view! { <span class="error-inline">{format!(" · {e}")}</span> })}
                </div>
            }
            .into_any()
        }
    }
}

// ---------------------------------------------------------------------------
// Files tab
// ---------------------------------------------------------------------------

fn encode_query(path: &str) -> String {
    percent_encoding::utf8_percent_encode(path, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn parent_path(p: &str) -> String {
    let t = p.trim_matches('/');
    if t.is_empty() {
        return String::new();
    }
    match t.rsplit_once('/') {
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

fn human_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    }
}

fn open_file(store: AppStore, sid: String, path: String, file: RwSignal<Option<Result<FileContent, String>>>) {
    wasm_bindgen_futures::spawn_local(async move {
        let token = store.token.get_untracked();
        let url = format!("/api/v1/sessions/{sid}/files/content?path={}", encode_query(&path));
        match api::api_get::<FileContent>(token.as_deref(), &url).await {
            Ok(content) => file.set(Some(Ok(content))),
            Err(e) => file.set(Some(Err(e.message))),
        }
    });
}

#[component]
pub fn FilesTab(session_id: String) -> impl IntoView {
    let store = expect_context::<AppStore>();
    let current = RwSignal::new(String::new());
    let listing = RwSignal::new(Option::<Result<FileListing, String>>::None);
    let file = RwSignal::new(Option::<Result<FileContent, String>>::None);

    let sid_load = session_id.clone();
    let load_dir = move |path: String| {
        let sid = sid_load.clone();
        file.set(None);
        listing.set(None);
        current.set(path.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            let url = format!("/api/v1/sessions/{sid}/files?path={}", encode_query(&path));
            let res = api::api_get::<FileListing>(token.as_deref(), &url).await;
            match res {
                Ok(l) => listing.set(Some(Ok(l))),
                Err(e) => listing.set(Some(Err(e.message))),
            }
        });
    };
    // Initial load of the workspace root.
    load_dir(String::new());

    let load_refresh = load_dir.clone();
    let load_up = load_dir.clone();
    let load_row = load_dir.clone();
    let sid_file = session_id.clone();

    view! {
        <div class="files-tab">
            <div class="row gap">
                <button class="btn small" on:click=move |_| load_refresh(current.get_untracked())>"刷新"</button>
                <button class="btn small" on:click=move |_| load_up(parent_path(&current.get_untracked()))>"上一级"</button>
                <span class="mono small ellipsis grow">
                    {move || {
                        let p = current.get();
                        if p.is_empty() { "/".to_string() } else { format!("/{p}") }
                    }}
                </span>
            </div>

            {move || match listing.get() {
                None => view! { <div class="empty small">"加载中…"</div> }.into_any(),
                Some(Err(e)) => view! { <div class="error-box">{e}</div> }.into_any(),
                Some(Ok(l)) => {
                    if l.entries.is_empty() {
                        view! { <div class="empty small">"空目录"</div> }.into_any()
                    } else {
                        let sid = sid_file.clone();
                        let load = load_row.clone();
                        view! {
                            <div class="file-list">
                                {l.entries
                                    .into_iter()
                                    .map(|e| {
                                        let path_dir = e.path.clone();
                                        let path_file = e.path.clone();
                                        let load = load.clone();
                                        let sid = sid.clone();
                                        let is_dir = e.is_dir;
                                        let size = if e.is_dir { String::new() } else { human_size(e.size) };
                                        view! {
                                            <div
                                                class="file-row"
                                                on:click=move |_| {
                                                    if is_dir {
                                                        load(path_dir.clone());
                                                    } else {
                                                        open_file(store, sid.clone(), path_file.clone(), file);
                                                    }
                                                }
                                            >
                                                <span class="file-icon">{if is_dir { "📁" } else { "📄" }}</span>
                                                <span class="file-name ellipsis grow">{e.name.clone()}</span>
                                                <span class="muted small">{size}</span>
                                            </div>
                                        }
                                    })
                                    .collect::<Vec<_>>()}
                            </div>
                        }
                        .into_any()
                    }
                }
            }}

            {move || {
                file.get().map(|r| view! {
                    <div class="file-viewer">
                        <div class="card-row">
                            <span class="mono small ellipsis grow">
                                {match &r {
                                    Ok(f) => format!(
                                        "{} ({} bytes{})",
                                        f.path,
                                        f.size,
                                        if f.truncated { ", 已截断" } else { "" }
                                    ),
                                    Err(_) => "读取失败".to_string(),
                                }}
                            </span>
                            <button class="btn ghost small" on:click=move |_| file.set(None)>"关闭"</button>
                        </div>
                        {match r {
                            Ok(f) => view! { <pre class="file-content">{f.content}</pre> }.into_any(),
                            Err(e) => view! { <div class="error-box">{e}</div> }.into_any(),
                        }}
                    </div>
                })
            }}
        </div>
    }
}

// ---------------------------------------------------------------------------
// Git diff tab
// ---------------------------------------------------------------------------

#[component]
pub fn DiffTab(session_id: String) -> impl IntoView {
    let store = expect_context::<AppStore>();
    let diff = RwSignal::new(Option::<Result<GitDiffView, String>>::None);

    let sid1 = session_id.clone();
    let load = move || {
        let sid = sid1.clone();
        diff.set(None);
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            match api::api_get::<GitDiffView>(token.as_deref(), &format!("/api/v1/sessions/{sid}/diff")).await {
                Ok(d) => diff.set(Some(Ok(d))),
                Err(e) => diff.set(Some(Err(e.message))),
            }
        });
    };
    load();
    let load_refresh = load.clone();

    view! {
        <div class="diff-tab">
            <div class="row gap">
                <button class="btn small" on:click=move |_| load_refresh()>"刷新"</button>
                <span class="mono small ellipsis grow">
                    {move || diff
                        .get()
                        .and_then(|r| r.ok())
                        .and_then(|d| d.branch)
                        .map(|b| format!("分支: {b}"))
                        .unwrap_or_default()}
                </span>
            </div>
            {move || match diff.get() {
                None => view! { <div class="empty small">"加载中…"</div> }.into_any(),
                Some(Err(e)) => view! { <div class="error-box">{e}</div> }.into_any(),
                Some(Ok(d)) => {
                    if d.status.is_empty() && d.diff.is_empty() {
                        view! { <div class="empty small">"工作区干净，没有未提交的改动。"</div> }.into_any()
                    } else {
                        view! {
                            <div class="status-list">
                                {d.status
                                    .into_iter()
                                    .map(|s| {
                                        view! {
                                            <div class="status-row">
                                                <span class="status-code mono">{s.status}</span>
                                                <span class="mono small ellipsis grow">{s.path}</span>
                                            </div>
                                        }
                                    })
                                    .collect::<Vec<_>>()}
                            </div>
                            {if d.diff.is_empty() {
                                view! { <p class="muted small">"（没有已跟踪文件的差异文本）"</p> }.into_any()
                            } else {
                                view! {
                                    <pre class="diff-content">{d.diff}</pre>
                                    {d.truncated.then(|| view! { <p class="muted small">"差异过大，已截断显示。"</p> })}
                                }
                                .into_any()
                            }}
                        }
                        .into_any()
                    }
                }
            }}
        </div>
    }
}