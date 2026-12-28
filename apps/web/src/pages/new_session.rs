//! Create a new session: choose an agent adapter, working directory (or saved project), model and title.

use leptos::prelude::*;

use agentbridge_protocol::*;

use crate::api;
use crate::store::{AppStore, Route};

#[component]
pub fn NewSessionPage() -> impl IntoView {
    let store = expect_context::<AppStore>();
    api::refresh_agents(store);
    api::refresh_projects(store);

    let (agent, set_agent) = signal(String::new());
    let (cwd, set_cwd) = signal(String::new());
    let (model, set_model) = signal(String::new());
    let (title, set_title) = signal(String::new());
    let (busy, set_busy) = signal(false);
    let (error, set_error) = signal(Option::<String>::None);
    let (proj_name, set_proj_name) = signal(String::new());

    // Auto-select the first available agent once the probe results arrive.
    Effect::new(move |_| {
        if agent.get_untracked().is_empty() {
            if let Some(a) = store.agents.get().into_iter().find(|a| a.available) {
                set_agent.set(a.kind);
            }
        }
    });

    let create = move |_| {
        if busy.get_untracked() {
            return;
        }
        let agent_v = agent.get_untracked();
        if agent_v.is_empty() {
            set_error.set(Some("请选择一个可用的 Agent".into()));
            return;
        }
        let cwd_v = cwd.get_untracked().trim().to_string();
        if cwd_v.is_empty() {
            set_error.set(Some("请输入工作目录，或点击下方已保存的项目".into()));
            return;
        }
        let model_v = model.get_untracked().trim().to_string();
        let title_v = title.get_untracked().trim().to_string();
        set_busy.set(true);
        set_error.set(None);
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            let req = CreateSessionRequest {
                agent: agent_v,
                cwd: Some(cwd_v),
                project_id: None,
                model: if model_v.is_empty() { None } else { Some(model_v) },
                title: if title_v.is_empty() { None } else { Some(title_v) },
            };
            match api::api_post::<_, SessionView>(token.as_deref(), "/api/v1/sessions", &req).await {
                Ok(view) => {
                    set_busy.set(false);
                    store.upsert_session(view.clone());
                    store.route.set(Route::Session(view.id));
                }
                Err(e) => {
                    set_busy.set(false);
                    set_error.set(Some(e.message));
                }
            }
        });
    };

    let save_project = move |_| {
        let name_v = proj_name.get_untracked().trim().to_string();
        let path_v = cwd.get_untracked().trim().to_string();
        if path_v.is_empty() {
            store.notify("请先填写工作目录");
            return;
        }
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            let req = CreateProjectRequest { name: name_v, path: path_v };
            match api::api_post::<_, Project>(token.as_deref(), "/api/v1/projects", &req).await {
                Ok(p) => {
                    store.notify(format!("已保存项目「{}」", p.name));
                    set_proj_name.set(String::new());
                    api::refresh_projects(store);
                }
                Err(e) => store.notify(format!("保存项目失败: {}", e.message)),
            }
        });
    };

    view! {
        <div class="page">
            <div class="page-head">
                <h2>"新建会话"</h2>
                <button class="btn small" on:click=move |_| api::refresh_agents(store)>"重新探测"</button>
            </div>

            <section class="section">
                <div class="section-title">"1. 选择 Agent"</div>
                {move || {
                    let agents = store.agents.get();
                    if agents.is_empty() {
                        view! { <div class="empty small">"正在探测本机可用的 Agent…"</div> }.into_any()
                    } else {
                        view! {
                            <div class="agent-grid">
                                <For
                                    each=move || store.agents.get()
                                    key=|a| (a.kind.clone(), a.available, a.version.clone())
                                    children=move |a: AgentProbeView| {
                                        let kind_click = a.kind.clone();
                                        let kind_val = a.kind.clone();
                                        let available = a.available;
                                        view! {
                                            <div
                                                class=move || {
                                                    let mut c = String::from("agent-card");
                                                    if agent.get() == kind_val { c.push_str(" active"); }
                                                    if !available { c.push_str(" disabled"); }
                                                    c
                                                }
                                                on:click=move |_| {
                                                    if available {
                                                        set_agent.set(kind_click.clone());
                                                        set_error.set(None);
                                                    }
                                                }
                                            >
                                                <div class="card-row">
                                                    <span class="title">{a.name.clone()}</span>
                                                    <span class=if a.available { "badge idle" } else { "badge stopped" }>
                                                        {if a.available { "可用" } else { "未安装" }}
                                                    </span>
                                                </div>
                                                <div class="meta">
                                                    <span class="mono small">{a.kind.clone()}</span>
                                                    {a.version.clone().map(|v| view! { <span class="chip ghost">{v}</span> })}
                                                </div>
                                                {a.note.clone().map(|n| view! { <div class="muted small">{n}</div> })}
                                                <div class="cap-row">
                                                    {cap_chip("流式", a.capabilities.streaming)}
                                                    {cap_chip("恢复", a.capabilities.resume)}
                                                    {cap_chip("中断", a.capabilities.interrupt)}
                                                    {cap_chip("审批", a.capabilities.approvals)}
                                                    {cap_chip("选模型", a.capabilities.model_selection)}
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

            <section class="section">
                <div class="section-title">"2. 工作目录"</div>
                <input
                    class="input mono"
                    placeholder="例如 /home/me/projects/demo 或相对工作区根目录的 demo"
                    prop:value=move || cwd.get()
                    on:input=move |ev| set_cwd.set(event_target_value(&ev))
                />
                <p class="muted small">"工作目录必须位于服务器配置的工作区根目录内。"</p>

                {move || {
                    let projects = store.projects.get();
                    if projects.is_empty() {
                        view! { <p class="muted small">"还没有保存的项目。创建会话后可把目录保存为项目，方便下次一键选择。"</p> }.into_any()
                    } else {
                        view! {
                            <div class="project-list">
                                <For
                                    each=move || store.projects.get()
                                    key=|p| (p.id.clone(), p.name.clone(), p.path.clone())
                                    children=move |p: Project| {
                                        let pick_path = p.path.clone();
                                        let del_id = p.id.clone();
                                        view! {
                                            <div class="project-chip">
                                                <button class="chip-btn" on:click=move |_| set_cwd.set(pick_path.clone())>
                                                    <span class="title">{p.name.clone()}</span>
                                                    <span class="mono small ellipsis">{p.path.clone()}</span>
                                                </button>
                                                <button
                                                    class="btn ghost small"
                                                    on:click={
                                                        let del_id = del_id.clone();
                                                        move |_| {
                                                            let del_id = del_id.clone();
                                                            wasm_bindgen_futures::spawn_local(async move {
                                                                let token = store.token.get_untracked();
                                                                match api::api_delete::<serde_json::Value>(
                                                                    token.as_deref(),
                                                                    &format!("/api/v1/projects/{del_id}"),
                                                                )
                                                                .await
                                                                {
                                                                    Ok(_) => api::refresh_projects(store),
                                                                    Err(e) => store.notify(format!("删除项目失败: {}", e.message)),
                                                                }
                                                            });
                                                        }
                                                    }
                                                >"移除"</button>
                                            </div>
                                        }
                                    }
                                />
                            </div>
                        }
                        .into_any()
                    }
                }}

                <div class="row gap">
                    <input
                        class="input"
                        placeholder="项目名称（保存当前目录为项目）"
                        prop:value=move || proj_name.get()
                        on:input=move |ev| set_proj_name.set(event_target_value(&ev))
                    />
                    <button class="btn small" on:click=save_project>"保存"</button>
                </div>
            </section>

            <section class="section">
                <div class="section-title">"3. 模型（可选）"</div>
                <input
                    class="input mono"
                    placeholder="留空使用 Agent 默认模型，例如 gpt-5-codex / claude-sonnet-4-5"
                    prop:value=move || model.get()
                    on:input=move |ev| set_model.set(event_target_value(&ev))
                />
                <div class="section-title mt">"4. 标题（可选）"</div>
                <input
                    class="input"
                    placeholder="留空自动生成"
                    prop:value=move || title.get()
                    on:input=move |ev| set_title.set(event_target_value(&ev))
                />
            </section>

            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            <button class="btn primary block" disabled=move || busy.get() on:click=create>
                {move || if busy.get() { "创建中…" } else { "创建并打开会话" }}
            </button>
        </div>
    }
}

fn cap_chip(label: &'static str, on: bool) -> AnyView {
    if on {
        view! { <span class="cap on">{label}</span> }.into_any()
    } else {
        view! { <span class="cap">{label}</span> }.into_any()
    }
}