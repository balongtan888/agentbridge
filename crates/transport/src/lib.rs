//! Transport primitives shared by the API layer (Axum WebSocket handlers).
//!
//! The HTTP/WebSocket upgrade itself lives in `agentbridge-api`; this crate
//! provides the transport-agnostic pieces:
//!
//! * [`Hub`] — registry of live WebSocket connections and their per-session
//!   subscriptions, allowing targeted fan-out of `ServerMessage`s.
//! * [`RateLimiter`] — in-memory keyed token bucket used to throttle
//!   sensitive REST calls (pairing attempts, approval decisions, …).
//!
//! Messages are hop-by-hop plaintext on the loopback/TLS link. For remote
//! access use HTTPS/WSS (reverse proxy or `agentbridge-relay`, which only ever
//! sees ciphertext-sized frames and never inspects content).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use agentbridge_protocol::ServerMessage;
use tokio::sync::mpsc;

pub type ConnId = u64;

struct Conn {
    device_id: Option<String>,
    tx: mpsc::UnboundedSender<ServerMessage>,
    subscriptions: HashSet<String>,
}

#[derive(Default)]
pub struct Hub {
    next_id: AtomicU64,
    conns: RwLock<HashMap<ConnId, Conn>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub id: ConnId,
    pub device_id: Option<String>,
    pub subscriptions: Vec<String>,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new connection. Returns its id and a receiver that yields
    /// outbound `ServerMessage`s for this connection.
    pub fn register(&self, device_id: Option<String>) -> (ConnId, mpsc::UnboundedReceiver<ServerMessage>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::unbounded_channel();
        let conn = Conn {
            device_id,
            tx,
            subscriptions: HashSet::new(),
        };
        self.conns.write().expect("hub lock").insert(id, conn);
        (id, rx)
    }

    pub fn unregister(&self, id: ConnId) {
        self.conns.write().expect("hub lock").remove(&id);
    }

    pub fn subscribe(&self, id: ConnId, session_id: &str) -> bool {
        let mut conns = self.conns.write().expect("hub lock");
        match conns.get_mut(&id) {
            Some(conn) => {
                conn.subscriptions.insert(session_id.to_string());
                true
            }
            None => false,
        }
    }

    pub fn unsubscribe(&self, id: ConnId, session_id: &str) -> bool {
        let mut conns = self.conns.write().expect("hub lock");
        match conns.get_mut(&id) {
            Some(conn) => conn.subscriptions.remove(session_id),
            None => false,
        }
    }

    pub fn subscribers(&self, session_id: &str) -> Vec<ConnId> {
        self.conns
            .read()
            .expect("hub lock")
            .iter()
            .filter(|(_, c)| c.subscriptions.contains(session_id))
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn send_to(&self, id: ConnId, msg: ServerMessage) -> bool {
        match self.conns.read().expect("hub lock").get(&id) {
            Some(conn) => conn.tx.send(msg).is_ok(),
            None => false,
        }
    }

    /// Send a message to every connection subscribed to `session_id`.
    /// Returns the number of connections the message was queued to.
    pub fn broadcast_session(&self, session_id: &str, msg: ServerMessage) -> usize {
        let conns = self.conns.read().expect("hub lock");
        let mut sent = 0;
        for conn in conns.values() {
            if conn.subscriptions.contains(session_id) && conn.tx.send(msg.clone()).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    /// Send to every connected client (used for session list updates).
    pub fn broadcast_all(&self, msg: ServerMessage) -> usize {
        let conns = self.conns.read().expect("hub lock");
        let mut sent = 0;
        for conn in conns.values() {
            if conn.tx.send(msg.clone()).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    /// Send to every connection belonging to a device (used for session list updates).
    pub fn broadcast_device(&self, device_id: &str, msg: ServerMessage) -> usize {
        let conns = self.conns.read().expect("hub lock");
        let mut sent = 0;
        for conn in conns.values() {
            if conn.device_id.as_deref() == Some(device_id) && conn.tx.send(msg.clone()).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    pub fn connections(&self) -> Vec<ConnectionInfo> {
        self.conns
            .read()
            .expect("hub lock")
            .iter()
            .map(|(id, c)| {
                let mut subs: Vec<String> = c.subscriptions.iter().cloned().collect();
                subs.sort();
                ConnectionInfo {
                    id: *id,
                    device_id: c.device_id.clone(),
                    subscriptions: subs,
                }
            })
            .collect()
    }

    pub fn connection_count(&self) -> usize {
        self.conns.read().expect("hub lock").len()
    }
}

// ---------------------------------------------------------------------------
// Rate limiter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Quota {
    /// Burst size.
    pub capacity: f64,
    /// Tokens refilled per second.
    pub refill_per_sec: f64,
}

impl Quota {
    pub fn new(capacity: u32, refill_per_sec: f64) -> Self {
        Self {
            capacity: capacity.max(1) as f64,
            refill_per_sec: refill_per_sec.max(0.01),
        }
    }

    /// Standard interactive quota: 30 burst, 5 req/s.
    pub fn interactive() -> Self {
        Self::new(30, 5.0)
    }

    /// Quota for brute-force sensitive endpoints: 10 burst, refill 1 token per `every`.
    pub fn sensitive(capacity: u32, every: Duration) -> Self {
        Self::new(capacity, 1.0 / every.as_secs_f64().max(0.001))
    }
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

pub struct RateLimiter {
    quota: Quota,
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl RateLimiter {
    pub fn new(quota: Quota) -> Self {
        Self {
            quota,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn quota(&self) -> Quota {
        self.quota
    }

    /// Try to consume one token for `key`. On failure returns how long to wait.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().expect("rate limiter lock");
        // Opportunistic cleanup to bound memory.
        if buckets.len() > 4096 {
            buckets.retain(|_, b| now.duration_since(b.last) < Duration::from_secs(600));
        }
        let bucket = buckets.entry(key.to_string()).or_insert(Bucket {
            tokens: self.quota.capacity,
            last: now,
        });
        let elapsed = now.duration_since(bucket.last).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.quota.refill_per_sec).min(self.quota.capacity);
        bucket.last = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            let deficit = 1.0 - bucket.tokens;
            Err(Duration::from_secs_f64(deficit / self.quota.refill_per_sec))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentbridge_protocol::ServerMessage;

    #[test]
    fn hub_registers_subscribes_and_broadcasts() {
        let hub = Hub::new();
        let (a, mut rx_a) = hub.register(Some("dev-1".into()));
        let (b, mut rx_b) = hub.register(Some("dev-2".into()));
        assert_eq!(hub.connection_count(), 2);

        assert!(hub.subscribe(a, "s1"));
        assert!(hub.subscribe(b, "s1"));
        let sent = hub.broadcast_session("s1", ServerMessage::Pong { ts: "t".into() });
        assert_eq!(sent, 2);
        assert!(matches!(rx_a.try_recv(), Ok(ServerMessage::Pong { .. })));
        assert!(matches!(rx_b.try_recv(), Ok(ServerMessage::Pong { .. })));

        // Only a subscribed to s2
        assert!(hub.subscribe(a, "s2"));
        assert_eq!(hub.subscribers("s2"), vec![a]);
        assert_eq!(
            hub.broadcast_device("dev-2", ServerMessage::Pong { ts: "t".into() }),
            1
        );
        assert!(matches!(rx_b.try_recv(), Ok(ServerMessage::Pong { .. })));
        assert!(rx_a.try_recv().is_err());

        assert!(hub.unsubscribe(a, "s1"));
        assert_eq!(hub.subscribers("s1"), vec![b]);
        hub.unregister(b);
        assert_eq!(hub.connection_count(), 1);
        assert!(!hub.subscribe(b, "s1"));
    }

    #[test]
    fn rate_limiter_enforces_burst_and_refill() {
        let limiter = RateLimiter::new(Quota::new(2, 100.0));
        assert!(limiter.check("k").is_ok());
        assert!(limiter.check("k").is_ok());
        assert!(limiter.check("k").is_err());
        assert!(limiter.check("other").is_ok());
        std::thread::sleep(Duration::from_millis(30));
        assert!(limiter.check("k").is_ok());
    }
}
