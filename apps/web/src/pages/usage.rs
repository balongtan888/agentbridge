//! Usage statistics page (token / cost totals per agent & model).

use leptos::prelude::*;

use crate::api;
use crate::format::{token_count, usd};
use crate::store::AppStore;

#[component]
pub fn UsagePage() -> impl IntoView {
    let store = expect_context::<AppStore>();
    api::refresh_usage(store);

    view! {
        <div class="page">
            <div class="page-head">
                <h2>"用量统计"</h2>
                <button class="btn small" on:click=move |_| api::refresh_usage(store)>"刷新"</button>
            </div>

            {move || match store.usage.get() {
                None => view! { <div class="empty small">"加载中…"</div> }.into_any(),
                Some(u) => view! {
                    <div class="stat-grid">
                        <div class="stat-card">
                            <div class="stat-value">{u.total_requests.to_string()}</div>
                            <div class="stat-label">"回合请求"</div>
                        </div>
                        <div class="stat-card">
                            <div class="stat-value">{token_count(u.total_tokens)}</div>
                            <div class="stat-label">"总 Token"</div>
                        </div>
                        <div class="stat-card">
                            <div class="stat-value">{token_count(u.input_tokens)}</div>
                            <div class="stat-label">"输入 Token"</div>
                        </div>
                        <div class="stat-card">
                            <div class="stat-value">{token_count(u.output_tokens)}</div>
                            <div class="stat-label">"输出 Token"</div>
                        </div>
                        <div class="stat-card wide">
                            <div class="stat-value">{usd(u.cost_usd)}</div>
                            <div class="stat-label">"累计费用（Agent 上报）"</div>
                        </div>
                    </div>

                    <section class="section">
                        <div class="section-title">"按 Agent / 模型"</div>
                        {if u.rows.is_empty() {
                            view! { <div class="empty small">"暂无用量记录。运行会话并获得 Agent 回复后，这里会统计 token 与费用。"</div> }.into_any()
                        } else {
                            view! {
                                <div class="usage-table">
                                    <div class="usage-row head">
                                        <span>"Agent"</span>
                                        <span>"模型"</span>
                                        <span class="num">"请求"</span>
                                        <span class="num">"输入"</span>
                                        <span class="num">"输出"</span>
                                        <span class="num">"费用"</span>
                                    </div>
                                    {u.rows.into_iter().map(|r| {
                                        view! {
                                            <div class="usage-row">
                                                <span class="ellipsis">{r.agent.clone()}</span>
                                                <span class="mono small ellipsis">{r.model.clone().unwrap_or_else(|| "默认".into())}</span>
                                                <span class="num">{r.requests.to_string()}</span>
                                                <span class="num">{token_count(r.input_tokens)}</span>
                                                <span class="num">{token_count(r.output_tokens)}</span>
                                                <span class="num">{usd(r.cost_usd)}</span>
                                            </div>
                                        }
                                    }).collect::<Vec<_>>()}
                                </div>
                            }.into_any()
                        }}
                    </section>
                }.into_any(),
            }}
        </div>
    }
}