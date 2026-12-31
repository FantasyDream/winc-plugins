//! Shared Content-Length JSON-RPC transport, thread pool, and path/URI helpers for Winc plugins.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    pub host: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct InboundMsg {
    pub method: Option<String>,
    pub id: Option<Value>,
    pub params: Value,
    pub raw: Value,
}

struct PendingWaiter {
    ready: bool,
    response: Option<Value>,
}

/// Thread-safe JSON-RPC 2.0 client over stdio (`Content-Length` framed).
#[derive(Clone)]
pub struct RpcTransport {
    write_lock: Arc<Mutex<()>>,
    next_id: Arc<AtomicI64>,
    pending: Arc<Mutex<HashMap<i64, Arc<(Mutex<PendingWaiter>, Condvar)>>>>,
}

impl Default for RpcTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl RpcTransport {
    pub fn new() -> Self {
        Self {
            write_lock: Arc::new(Mutex::new(())),
            next_id: Arc::new(AtomicI64::new(1)),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn send_notification(&self, method: &str, params: Value) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let _ = self.write_frame(&payload);
    }

    pub fn notify(&self, message: &str, level: &str) {
        self.send_notification(
            "winc/notify",
            json!({
                "message": message,
                "level": level,
            }),
        );
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Value {
        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let waiter = Arc::new((
            Mutex::new(PendingWaiter {
                ready: false,
                response: None,
            }),
            Condvar::new(),
        ));
        {
            let mut map = self.pending.lock().unwrap();
            map.insert(req_id, Arc::clone(&waiter));
        }

        let payload = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        if self.write_frame(&payload).is_err() {
            let mut map = self.pending.lock().unwrap();
            map.remove(&req_id);
            return json!({"error": {"code": -32000, "message": "write failed"}});
        }

        let (lock, cvar) = &*waiter;
        let deadline = Instant::now() + timeout;
        let mut guard = lock.lock().unwrap();
        while !guard.ready {
            let now = Instant::now();
            if now >= deadline {
                let mut map = self.pending.lock().unwrap();
                map.remove(&req_id);
                return json!({"error": {"code": -32000, "message": "timeout"}});
            }
            let (g, res) = cvar.wait_timeout(guard, deadline - now).unwrap();
            guard = g;
            if res.timed_out() && !guard.ready {
                let mut map = self.pending.lock().unwrap();
                map.remove(&req_id);
                return json!({"error": {"code": -32000, "message": "timeout"}});
            }
        }
        guard
            .response
            .take()
            .unwrap_or_else(|| json!({"error": {"code": -32603, "message": "missing response"}}))
    }

    pub fn resolve_rpc(&self, msg: &Value) -> bool {
        let Some(req_id) = msg.get("id").and_then(|v| v.as_i64()) else {
            return false;
        };
        let entry = {
            let mut map = self.pending.lock().unwrap();
            map.remove(&req_id)
        };
        if let Some(waiter) = entry {
            let (lock, cvar) = &*waiter;
            let mut guard = lock.lock().unwrap();
            guard.response = Some(msg.clone());
            guard.ready = true;
            cvar.notify_all();
            true
        } else {
            false
        }
    }

    fn write_frame(&self, payload: &Value) -> io::Result<()> {
        let body = serde_json::to_vec(payload)?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let _guard = self.write_lock.lock().unwrap();
        let stdout = io::stdout();
        let mut out = stdout.lock();
        out.write_all(header.as_bytes())?;
        out.write_all(&body)?;
        out.flush()
    }
}

pub fn read_message<R: BufRead>(reader: &mut R) -> Option<Value> {
    let mut length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse::<usize>().ok();
        }
    }
    let len = length?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    serde_json::from_slice::<Value>(&buf).ok()
}

pub fn run_stdio_loop<F>(mut on_message: F)
where
    F: FnMut(Value) -> bool,
{
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    while let Some(msg) = read_message(&mut reader) {
        if !on_message(msg) {
            break;
        }
    }
}

/// Fixed-size background worker pool.
#[derive(Clone)]
pub struct ThreadPool {
    sender: Arc<Mutex<Option<mpsc::Sender<Box<dyn FnOnce() + Send + 'static>>>>>,
}

impl ThreadPool {
    pub fn new(workers: usize) -> Self {
        let count = workers.max(1);
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send + 'static>>();
        let rx = Arc::new(Mutex::new(rx));
        for idx in 0..count {
            let rx_cloned = Arc::clone(&rx);
            let _ = thread::Builder::new()
                .name(format!("winc-worker-{idx}"))
                .spawn(move || {
                    while let Ok(job) = rx_cloned.lock().unwrap().recv() {
                        job();
                    }
                });
        }
        Self {
            sender: Arc::new(Mutex::new(Some(tx))),
        }
    }

    pub fn spawn<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if let Some(tx) = self.sender.lock().unwrap().as_ref() {
            let _ = tx.send(Box::new(f));
        }
    }

    pub fn shutdown(&self) {
        let _ = self.sender.lock().unwrap().take();
    }
}

pub fn short_id(prefix: &str, key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    format!("{prefix}:{hex}")
}

pub fn clip_text(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_owned();
    }
    let keep = limit.saturating_sub(1);
    let mut out: String = chars[..keep].iter().collect();
    out.push('…');
    out
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let (host, raw_path) = if let Some(after) = rest.strip_prefix('/') {
        ("", format!("/{after}"))
    } else if let Some(idx) = rest.find('/') {
        (&rest[..idx], rest[idx..].to_owned())
    } else {
        return None;
    };
    let decoded = percent_decode(&raw_path);
    let mut out = if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        format!("//{host}{decoded}")
    } else {
        decoded
    };
    let bytes = out.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        out = out[1..].to_owned();
    }
    if cfg!(windows) {
        let b = out.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            out = out.replace('/', "\\");
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn path_to_uri(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let mut encoded = String::with_capacity(norm.len() + 16);
    if !norm.starts_with('/') {
        encoded.push('/');
    }
    for b in norm.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(b as char);
            }
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    format!("file://{encoded}")
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                } else if !matches!(stack.last(), Some(Component::RootDir | Component::Prefix(_))) {
                    stack.push(comp);
                }
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.iter().collect()
    }
}

pub fn norm_path_cmp(path: &str) -> String {
    normalize_lexical(Path::new(path)).to_string_lossy().into_owned()
}

pub fn apply_workspace_ref(v: &Value) -> (Option<String>, Option<RemoteRef>) {
    let Some(obj) = v.as_object() else {
        return (None, None);
    };
    if let Some(remote) = obj.get("remote").and_then(|r| r.as_object())
        && let Some(path) = remote.get("path").and_then(|p| p.as_str())
    {
        let host = remote.get("host").and_then(|h| h.as_str()).unwrap_or("");
        return (
            None,
            Some(RemoteRef {
                host: host.to_owned(),
                path: path.to_owned(),
            }),
        );
    }
    if let Some(path) = obj.get("path").and_then(|p| p.as_str())
        && !path.is_empty()
    {
        return (Some(path.to_owned()), None);
    }
    (None, None)
}

pub fn apply_folders(v: &Value) -> Vec<String> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("remote").is_some_and(|r| !r.is_null()) {
            continue;
        }
        if let Some(p) = obj.get("path").and_then(|p| p.as_str())
            && !p.is_empty()
        {
            out.push(p.to_owned());
        }
    }
    out
}

pub fn is_in_workspace(path: &str, roots: &[String]) -> bool {
    let target = normalize_lexical(Path::new(path));
    for root in roots {
        let base = normalize_lexical(Path::new(root));
        if target.starts_with(&base) {
            return true;
        }
    }
    false
}

pub fn display_rel_path(path: &str, roots: &[String]) -> String {
    let target = normalize_lexical(Path::new(path));
    for root in roots {
        let base = normalize_lexical(Path::new(root));
        if let Ok(rel) = target.strip_prefix(&base) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    path.to_owned()
}
