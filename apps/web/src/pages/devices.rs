//! Devices page: paired devices, revoke, generate pairing code + QR for another phone.

use leptos::prelude::*;

use agentbridge_protocol::*;

use crate::api;
use crate::format::*;
use crate::store::AppStore;

#[component]
pub fn DevicesPage() -> impl IntoView {
    let store = expect_context::<AppStore>();
    api::refresh_devices(store);

    let pairing = RwSignal::new(Option::<PairingCodeView>::None);
    let busy = RwSignal::new(false);

    let generate = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let token = store.token.get_untracked();
            match api::api_post_empty::<PairingCodeView>(token.as_deref(), "/api/v1/devices/pairing-code").await {
                Ok(view) => {
                    busy.set(false);
                    pairing.set(Some(view));
                }
                Err(e) => {
                    busy.set(false);
                    store.notify(format!("生成配对码失败: {}", e.message));
                }
            }
        });
    };

    view! {
        <div class="page">
            <div class="page-head">
                <h2>"设备"</h2>
                <button class="btn small" on:click=move |_| api::refresh_devices(store)>"刷新"</button>
            </div>

            <section class="section">
                <button class="btn primary block" disabled=move || busy.get() on:click=generate>
                    {move || if busy.get() { "生成中…" } else { "+ 生成配对码（配对新手机）" }}
                </button>

                {move || pairing.get().map(|p| view! {
                    <div class="pairing-card">
                        <div class="label">"一次性配对码（10 分钟内有效）"</div>
                        <div class="pair-code mono">{p.code.clone()}</div>
                        <div class="muted small">{format!("过期时间: {}", full_time(&p.expires_at))}</div>
                        {p.qr_svg.clone().map(|svg| view! { <div class="qr" inner_html=svg></div> })}
                        <div class="mono small break">{p.url.clone()}</div>
                        <p class="hint">"用手机浏览器扫描二维码或打开上面的链接，即可进入配对页并自动填入配对码。"</p>
                        <button class="btn ghost small" on:click=move |_| pairing.set(None)>"收起"</button>
                    </div>
                })}
            </section>

            <section class="section">
                <div class="section-title">"已配对设备"</div>
                <div class="card-list">
                    <For
                        each=move || store.devices.get()
                        key=|d| (d.id.clone(), d.revoked, d.is_current, d.last_seen_at.clone(), d.name.clone())
                        children=move |d: DeviceView| {
                            let revoke_id = d.id.clone();
                            let can_revoke = !d.is_current && !d.revoked;
                            view! {
                                <div class=if d.revoked { "card device-card revoked" } else { "card device-card" }>
                                    <div class="card-row">
                                        <span class="title ellipsis">{d.name.clone()}</span>
                                        {if d.is_current {
                                            view! { <span class="badge running">"本机"</span> }.into_any()
                                        } else if d.revoked {
                                            view! { <span class="badge stopped">"已撤销"</span> }.into_any()
                                        } else {
                                            view! { <span class="badge idle">"有效"</span> }.into_any()
                                        }}
                                    </div>
                                    <div class="meta">
                                        <span class="chip">{device_kind_label(&d.kind)}</span>
                                        <span class="muted small">{format!("配对于 {}", short_time(&d.created_at))}</span>
                                        {d.last_seen_at.clone().map(|t| view! { <span class="muted small">{format!("最近活跃 {}", short_time(&t))}</span> })}
                                    </div>
                                    <div class="meta">
                                        <span class="mono small muted">{format!("id {}", short_id(&d.id))}</span>
                                    </div>
                                    {can_revoke.then(|| view! {
                                        <div class="row gap mt">
                                            <button
                                                class="btn danger small"
                                                on:click={
                                                    let revoke_id = revoke_id.clone();
                                                    move |_| {
                                                        let revoke_id = revoke_id.clone();
                                                        wasm_bindgen_futures::spawn_local(async move {
                                                            let token = store.token.get_untracked();
                                                            match api::api_delete::<serde_json::Value>(
                                                                token.as_deref(),
                                                                &format!("/api/v1/devices/{revoke_id}"),
                                                            )
                                                            .await
                                                            {
                                                                Ok(_) => {
                                                                    store.notify("设备已撤销，其令牌立即失效");
                                                                    api::refresh_devices(store);
                                                                }
                                                                Err(e) => store.notify(format!("撤销失败: {}", e.message)),
                                                            }
                                                        });
                                                    }
                                                }
                                            >"撤销此设备"</button>
                                        </div>
                                    })}
                                </div>
                            }
                        }
                    />
                </div>
            </section>

            <section class="section">
                <div class="section-title">"本机会话"</div>
                <button class="btn danger block" on:click=move |_| api::logout(store)>"退出登录（清除本机令牌）"</button>
                <p class="hint">"退出仅清除此浏览器保存的令牌；如需让令牌彻底失效，请在设备列表中撤销该设备。"</p>
            </section>
        </div>
    }
}