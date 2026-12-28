//! Global client state.

use agentbridge_protocol::*;
use leptos::prelude::*;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Route {
    Sessions,
    NewSession,
    Session(String),
    Devices,
    Providers,
    Usage,
}

#[derive(Clone, Copy)]
pub struct AppStore {
    pub token: RwSignal<Option<String>>,
    pub route: RwSignal<Route>,
    pub me: RwSignal<Option<DeviceView>>,
    pub server: RwSignal<Option<ServerInfo>>,
    pub sessions: RwSignal<Vec<SessionView>>,
    pub agents: RwSignal<Vec<AgentProbeView>>,
    pub devices: RwSignal<Vec<DeviceView>>,
    pub providers: RwSignal<Vec<ProviderView>>,
    pub projects: RwSignal<Vec<Project>>,
    pub usage: RwSignal<Option<UsageSummary>>,
    /// WebSocket connected & handshake (`hello`) received.
    pub ws_connected: RwSignal<bool>,
    /// True while a connection attempt is in flight.
    pub ws_connecting: RwSignal<bool>,
    /// Connection generation; bumped to abandon an old socket.
    pub ws_gen: RwSignal<u32>,
    /// Next automatic reconnect delay in ms (exponential backoff, capped at 15 s; reset on `hello`).
    pub reconnect_delay_ms: RwSignal<u32>,
    /// Session currently displayed in the detail page (and subscribed on the WS).
    pub current_sub: RwSignal<Option<String>>,
    /// Live view of the current session.
    pub detail: RwSignal<Option<SessionView>>,
    /// Timeline of the current session (deduplicated by `seq`, sorted ascending).
    pub events: RwSignal<Vec<EventEnvelope>>,
    pub toast: RwSignal<Option<String>>,
    /// Pairing code prefilled from `?pair=...`.
    pub pair_code: RwSignal<String>,
}

impl AppStore {
    pub fn new() -> Self {
        Self {
            token: RwSignal::new(None),
            route: RwSignal::new(Route::Sessions),
            me: RwSignal::new(None),
            server: RwSignal::new(None),
            sessions: RwSignal::new(Vec::new()),
            agents: RwSignal::new(Vec::new()),
            devices: RwSignal::new(Vec::new()),
            providers: RwSignal::new(Vec::new()),
            projects: RwSignal::new(Vec::new()),
            usage: RwSignal::new(None),
            ws_connected: RwSignal::new(false),
            ws_connecting: RwSignal::new(false),
            ws_gen: RwSignal::new(0),
            reconnect_delay_ms: RwSignal::new(1000),
            current_sub: RwSignal::new(None),
            detail: RwSignal::new(None),
            events: RwSignal::new(Vec::new()),
            toast: RwSignal::new(None),
            pair_code: RwSignal::new(String::new()),
        }
    }

    pub fn notify(&self, msg: impl Into<String>) {
        self.toast.set(Some(msg.into()));
    }

    /// Merge a batch of envelopes into the current timeline (dedupe by seq).
    pub fn merge_events(&self, incoming: impl IntoIterator<Item = EventEnvelope>) {
        let mut events = self.events.get_untracked();
        let mut changed = false;
        for env in incoming {
            if !events.iter().any(|e| e.seq == env.seq) {
                events.push(env);
                changed = true;
            }
        }
        if changed {
            events.sort_by_key(|e| e.seq);
            self.events.set(events);
        }
    }

    /// Update one session in the global list.
    pub fn upsert_session(&self, session: SessionView) {
        let mut list = self.sessions.get_untracked();
        if let Some(existing) = list.iter_mut().find(|s| s.id == session.id) {
            *existing = session.clone();
        } else {
            list.insert(0, session.clone());
        }
        self.sessions.set(list);
    }
}

impl Default for AppStore {
    fn default() -> Self {
        Self::new()
    }
}