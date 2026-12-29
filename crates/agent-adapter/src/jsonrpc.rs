//! Newline-delimited JSON-RPC 2.0 over a child process' stdio.
//!
//! Shared by the Codex `app-server` adapter and the ACP adapter. Handles both
//! directions: our requests/notifications and server-initiated requests
//! (e.g. approval prompts) plus notifications.
//!
//! The request writer is synchronous behind a short std mutex (lines are tiny);
//! reading happens in a background tokio task so both adapters can freely
//! interleave `select!` on commands and incoming messages.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use crate::{AdapterError, AdapterResult};

#[derive(Debug, Clone)]
pub enum RpcOutcome {
    Ok(Value),
    Err { code: i64, message: String },
}

/// Messages initiated by the peer (the agent process).
#[derive(Debug, Clone)]
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// A JSON line that is neither a JSON-RPC response nor a JSON-RPC request
    /// (used by line protocols such as Claude Code's `stream-json`).
    Raw(Value),
    /// The child's stdout closed (process exited or crashed).
    Exit,
}

pub struct PendingCall {
    pub id: u64,
    pub rx: oneshot::Receiver<RpcOutcome>,
}

pub struct StdioRpc {
    child: Child,
    /// Outbound lines are handed to a dedicated writer task (non-blocking, ordered).
    stdin: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<RpcOutcome>>>>,
    /// Set once the reader task observed EOF (child exited); new requests fail fast.
    closed: Arc<AtomicBool>,
    incoming_rx: mpsc::UnboundedReceiver<Incoming>,
    stderr_tail: Arc<StdMutex<String>>,
}

impl StdioRpc {
    /// Spawn a child process speaking newline-delimited JSON-RPC on stdio.
    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        envs: &[(String, String)],
    ) -> AdapterResult<Self> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AdapterError::NotFound(program.to_string())
            } else {
                AdapterError::Spawn(format!("{program}: {e}"))
            }
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AdapterError::Spawn("no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AdapterError::Spawn("no stdout".into()))?;
        let stderr = child.stderr.take();

        // Writer task: serialize outbound lines onto the child's stdin.
        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let mut stdin = stdin;
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });

        let pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<RpcOutcome>>>> =
            Arc::new(StdMutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let stderr_tail = Arc::new(StdMutex::new(String::new()));
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();

        // Reader task: parse every stdout line and route it.
        {
            let pending = pending.clone();
            let closed = closed.clone();
            let incoming_tx = incoming_tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    match read_next_line(&mut reader, &mut line, MAX_RPC_LINE_BYTES).await {
                        Ok(Some(truncated)) => {
                            if truncated {
                                tracing::warn!(
                                    target: "agentbridge::rpc",
                                    "ignoring oversized JSON-RPC line (> {MAX_RPC_LINE_BYTES} bytes)"
                                );
                                continue;
                            }
                            let text = String::from_utf8_lossy(&line);
                            let text = text.trim();
                            if text.is_empty() {
                                continue;
                            }
                            // Tolerate non-JSON banner lines from CLIs.
                            let msg: Value = match serde_json::from_str(text) {
                                Ok(v) => v,
                                Err(_) => {
                                    tracing::debug!(target: "agentbridge::rpc", "ignoring non-JSON line: {}", truncate(text, 200));
                                    continue;
                                }
                            };
                            route_message(&msg, &pending, &incoming_tx);
                        }
                        Ok(None) => break,
                        Err(_) => break,
                    }
                }
                // Peer closed stdout: fail in-flight calls and notify Exit.
                // Mark closed first so concurrent `start_request` calls abort
                // instead of parking in `pending` forever.
                closed.store(true, Ordering::SeqCst);
                pending.lock().unwrap().clear();
                let _ = incoming_tx.send(Incoming::Exit);
            });
        }

        // Stderr task: keep the last few lines for diagnostics.
        if let Some(stderr) = stderr {
            let stderr_tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    tracing::debug!(target: "agentbridge::agent-stderr", "{}", truncate(line, 400));
                    let mut tail = stderr_tail.lock().unwrap();
                    if !tail.is_empty() {
                        tail.push('\n');
                    }
                    tail.push_str(&truncate(line, 300));
                    // keep only the last ~4 KiB
                    if tail.len() > 4096 {
                        let cut = tail.len() - 4096;
                        let cut = tail.floor_char_boundary_safe(cut);
                        tail.drain(..cut);
                    }
                }
            });
        }

        Ok(Self {
            child,
            stdin: stdin_tx,
            next_id: AtomicU64::new(1),
            pending,
            closed,
            incoming_rx,
            stderr_tail,
        })
    }

    /// Write one JSON value as a line to the child's stdin.
    pub fn send_value(&self, value: &Value) -> AdapterResult<()> {
        let mut line = serde_json::to_string(value).map_err(|e| AdapterError::Protocol(e.to_string()))?;
        line.push('\n');
        self.stdin.send(line).map_err(|_| AdapterError::Exited)
    }

    /// Send a JSON-RPC request without waiting; use `wait_response` to await it.
    pub fn start_request(&self, method: &str, params: Value) -> AdapterResult<PendingCall> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(AdapterError::Exited);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        // Re-check after registering: if the reader exited in between, the map
        // was already cleared and nobody would ever resolve this call.
        if self.closed.load(Ordering::SeqCst) {
            self.pending.lock().unwrap().remove(&id);
            return Err(AdapterError::Exited);
        }
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(e) = self.send_value(&msg) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        Ok(PendingCall { id, rx })
    }

    /// Await the response for a previously started request.
    pub async fn wait_response(rx: oneshot::Receiver<RpcOutcome>) -> AdapterResult<Value> {
        match rx.await {
            Ok(RpcOutcome::Ok(v)) => Ok(v),
            Ok(RpcOutcome::Err { code, message }) => {
                Err(AdapterError::Protocol(format!("rpc error {code}: {message}")))
            }
            Err(_) => Err(AdapterError::Exited),
        }
    }

    /// Send a request and wait for its response with a timeout.
    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> AdapterResult<Value> {
        let call = self.start_request(method, params)?;
        match tokio::time::timeout(timeout, Self::wait_response(call.rx)).await {
            Ok(res) => res,
            Err(_) => {
                self.pending.lock().unwrap().remove(&call.id);
                Err(AdapterError::Timeout(format!("response to `{method}`")))
            }
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> AdapterResult<()> {
        self.send_value(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    pub fn respond(&self, id: &Value, result: Value) -> AdapterResult<()> {
        self.send_value(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    pub fn respond_error(&self, id: &Value, code: i64, message: &str) -> AdapterResult<()> {
        self.send_value(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message}
        }))
    }

    /// Receive the next peer-initiated message (notification / request / exit).
    pub async fn recv(&mut self) -> Option<Incoming> {
        self.incoming_rx.recv().await
    }

    /// Non-blocking variant of [`recv`]: returns a message that is already queued, if any.
    /// Useful to drain ordered notifications that arrived before a response.
    pub fn try_recv(&mut self) -> Option<Incoming> {
        self.incoming_rx.try_recv().ok()
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_tail.lock().unwrap().clone()
    }

    /// Terminate the child process and reap it.
    pub async fn kill(&mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
    }
}

/// Maximum assembled JSON-RPC line size accepted from a child process.
/// Longer lines are discarded while streaming instead of being buffered,
/// so a buggy or hostile adapter cannot exhaust memory with one huge line.
const MAX_RPC_LINE_BYTES: usize = 1024 * 1024;

/// Read one newline-delimited line without ever retaining more than `max`
/// bytes in `line`. Returns `Ok(None)` at EOF, otherwise `Some(truncated)`.
async fn read_next_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Option<bool>> {
    line.clear();
    let mut truncated = false;
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(if line.is_empty() && !truncated {
                None
            } else {
                Some(truncated)
            });
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let take = newline.unwrap_or(buf.len());
        if !truncated {
            if line.len().saturating_add(take) <= max {
                line.extend_from_slice(&buf[..take]);
            } else {
                truncated = true;
                line.clear();
            }
        }
        reader.consume(if newline.is_some() { take + 1 } else { take });
        if newline.is_some() {
            return Ok(Some(truncated));
        }
    }
}

fn route_message(
    msg: &Value,
    pending: &Arc<StdMutex<HashMap<u64, oneshot::Sender<RpcOutcome>>>>,
    incoming_tx: &mpsc::UnboundedSender<Incoming>,
) {
    let has_method = msg.get("method").and_then(|m| m.as_str()).is_some();
    let has_id = msg.get("id").map(|v| !v.is_null()).unwrap_or(false);

    if !has_method {
        // Response to one of our JSON-RPC requests?
        let looks_like_response = has_id && (msg.get("result").is_some() || msg.get("error").is_some());
        if looks_like_response {
            if let Some(id_val) = msg.get("id") {
                let key = id_val
                    .as_u64()
                    .or_else(|| id_val.as_str().and_then(|s| s.parse::<u64>().ok()));
                if let Some(key) = key {
                    if let Some(tx) = pending.lock().unwrap().remove(&key) {
                        let outcome = if let Some(err) = msg.get("error") {
                            RpcOutcome::Err {
                                code: err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1),
                                message: err
                                    .get("message")
                                    .and_then(|m| m.as_str())
                                    .unwrap_or("unknown error")
                                    .to_string(),
                            }
                        } else {
                            RpcOutcome::Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                        };
                        let _ = tx.send(outcome);
                    }
                }
            }
            return;
        }
        // Not JSON-RPC: forward the parsed line verbatim (line-protocol adapters).
        let _ = incoming_tx.send(Incoming::Raw(msg.clone()));
        return;
    }

    let method = msg["method"].as_str().unwrap_or_default().to_string();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    if has_id {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let _ = incoming_tx.send(Incoming::Request { id, method, params });
    } else {
        let _ = incoming_tx.send(Incoming::Notification { method, params });
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let cut = s.floor_char_boundary_safe(max);
        format!("{}…", &s[..cut])
    }
}

trait FloorCharBoundary {
    fn floor_char_boundary_safe(&self, idx: usize) -> usize;
}

impl FloorCharBoundary for str {
    fn floor_char_boundary_safe(&self, idx: usize) -> usize {
        if idx >= self.len() {
            return self.len();
        }
        let mut i = idx;
        while i > 0 && !self.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip_with_echo_script() {
        // A tiny python JSON-RPC echo peer: answers `ping`, sends one notification
        // and one server->client request after the handshake.
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    if 'method' in msg and 'id' in msg:
        if msg['method'] == 'ping':
            print(json.dumps({"jsonrpc":"2.0","id":msg['id'],"result":{"pong":True}}), flush=True)
            print(json.dumps({"jsonrpc":"2.0","method":"hello","params":{"x":1}}), flush=True)
            print(json.dumps({"jsonrpc":"2.0","id":"srv-1","method":"ask","params":{"q":"ok?"}}), flush=True)
        elif msg['method'] == 'fail':
            print(json.dumps({"jsonrpc":"2.0","id":msg['id'],"error":{"code":-32000,"message":"nope"}}), flush=True)
    elif 'method' not in msg:
        if msg.get('id') == 'srv-1':
            print(json.dumps({"jsonrpc":"2.0","method":"answered","params":msg.get('result')}), flush=True)
"#;
        let mut rpc = StdioRpc::spawn("python3", &["-c".into(), script.into()], None, &[]).unwrap();
        let res = rpc
            .request("ping", json!({}), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(res["pong"], json!(true));

        // notification
        match rpc.recv().await.unwrap() {
            Incoming::Notification { method, params } => {
                assert_eq!(method, "hello");
                assert_eq!(params["x"], json!(1));
            }
            other => panic!("unexpected {other:?}"),
        }
        // server->client request, answer it
        match rpc.recv().await.unwrap() {
            Incoming::Request { id, method, .. } => {
                assert_eq!(method, "ask");
                rpc.respond(&id, json!({"answer":"yes"})).unwrap();
            }
            other => panic!("unexpected {other:?}"),
        }
        match rpc.recv().await.unwrap() {
            Incoming::Notification { method, params } => {
                assert_eq!(method, "answered");
                assert_eq!(params["answer"], json!("yes"));
            }
            other => panic!("unexpected {other:?}"),
        }
        // error mapping
        let err = rpc
            .request("fail", json!({}), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, AdapterError::Protocol(_)));
        assert!(rpc.alive());
        rpc.kill().await;
    }

    #[tokio::test]
    async fn oversized_line_is_discarded_without_buffering_and_next_line_survives() {
        let mut data = vec![b'x'; 64];
        data.push(b'\n');
        data.extend_from_slice(b"{\"ok\":true}\n");
        data.extend_from_slice(b"last-without-newline");
        let mut reader = BufReader::new(&data[..]);
        let mut line = Vec::new();
        assert_eq!(read_next_line(&mut reader, &mut line, 32).await.unwrap(), Some(true));
        assert!(line.is_empty(), "oversized line must not be retained");
        assert_eq!(read_next_line(&mut reader, &mut line, 32).await.unwrap(), Some(false));
        assert_eq!(line, b"{\"ok\":true}");
        assert_eq!(read_next_line(&mut reader, &mut line, 32).await.unwrap(), Some(false));
        assert_eq!(line, b"last-without-newline");
        assert_eq!(read_next_line(&mut reader, &mut line, 32).await.unwrap(), None);
    }

    #[tokio::test]
    async fn exit_is_reported() {
        let mut rpc = StdioRpc::spawn("sh", &["-c".into(), "exit 0".into()], None, &[]).unwrap();
        let msg = tokio::time::timeout(Duration::from_secs(5), rpc.recv())
            .await
            .unwrap();
        assert!(matches!(msg, Some(Incoming::Exit)));
    }

    #[tokio::test]
    async fn missing_binary_maps_to_not_found() {
        let err = match StdioRpc::spawn("definitely-not-real-binary-abc", &[], None, &[]) {
            Err(e) => e,
            Ok(_) => panic!("spawning a missing binary must fail"),
        };
        assert!(matches!(err, AdapterError::NotFound(_)));
    }
}
