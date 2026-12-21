//! One WebSocket to the browser, owned by a single IO thread.
//!
//! Commands are queued to the thread; replies are routed back by id to whoever asked (a blocking
//! caller waiting on a channel, or an async caller awaiting a oneshot). Events (console, network,
//! uncaught errors) are filed into a per-session log that pages read from. Because the socket is no
//! longer owned by the caller, many pages, on many threads or tasks, can share one browser.
use crate::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use tungstenite::{Message, WebSocket, stream::MaybeTlsStream};

pub(crate) type Reply = Box<dyn FnOnce(std::result::Result<Value, String>) + Send>;

/// One `console.*` call in a page.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsoleMessage {
    /// `log`, `error`, `warning`, `info`, ...
    pub kind: String,
    pub text: String,
}

/// One network request seen by a page, filled in as the response (or failure) arrives.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkEntry {
    pub id: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub mime: Option<String>,
    /// Set when the request failed (blocked, refused, aborted).
    pub failed: Option<String>,
}

#[derive(Default)]
pub(crate) struct PageLog {
    pub console: Mutex<Vec<ConsoleMessage>>,
    pub errors: Mutex<Vec<String>>,
    pub network: Mutex<Vec<NetworkEntry>>,
}

pub(crate) struct Connection {
    tx: mpsc::Sender<String>,
    next_id: AtomicU64,
    pending: Arc<Mutex<HashMap<u64, Reply>>>,
    logs: Arc<Mutex<HashMap<String, Arc<PageLog>>>>,
    closed: Arc<AtomicBool>,
}

impl Connection {
    pub(crate) fn connect(ws_url: &str) -> Result<Connection> {
        let (mut ws, _) = tungstenite::connect(ws_url)?;
        if let MaybeTlsStream::Plain(s) = ws.get_mut() {
            s.set_read_timeout(Some(Duration::from_millis(5)))?;
        }
        let (tx, rx) = mpsc::channel::<String>();
        let pending: Arc<Mutex<HashMap<u64, Reply>>> = Arc::default();
        let logs: Arc<Mutex<HashMap<String, Arc<PageLog>>>> = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));
        let (p, l, c) = (pending.clone(), logs.clone(), closed.clone());
        std::thread::spawn(move || io_loop(ws, rx, p, l, c));
        Ok(Connection { tx, next_id: AtomicU64::new(0), pending, logs, closed })
    }

    /// Queue a command; `reply` runs on the IO thread when the answer (or a failure) arrives.
    pub(crate) fn submit(&self, method: &str, params: Value, session: Option<&str>, reply: Reply) {
        if self.closed.load(Ordering::SeqCst) {
            reply(Err("browser connection closed".into()));
            return;
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        self.pending.lock().unwrap().insert(id, reply);
        if self.tx.send(msg.to_string()).is_err() || self.closed.load(Ordering::SeqCst) {
            let r = self.pending.lock().unwrap().remove(&id);
            if let Some(r) = r {
                r(Err("browser connection closed".into()));
            }
        }
    }

    /// Send one command and block for its reply.
    pub(crate) fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.submit(method, params, session, Box::new(move |r| { let _ = tx.send(r); }));
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(format!("timed out waiting for {method}").into()),
        }
    }

    /// Send one command and await its reply without blocking a thread.
    pub(crate) async fn call_async(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.submit(method, params, session, Box::new(move |r| { let _ = tx.send(r); }));
        match rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(format!("connection dropped while waiting for {method}").into()),
        }
    }

    pub(crate) fn is_closed(&self) -> bool { self.closed.load(Ordering::SeqCst) }

    pub(crate) fn register_log(&self, session: &str) -> Arc<PageLog> {
        let log = Arc::new(PageLog::default());
        self.logs.lock().unwrap().insert(session.to_string(), log.clone());
        log
    }

    pub(crate) fn unregister_log(&self, session: &str) {
        self.logs.lock().unwrap().remove(session);
    }
}

type Ws = WebSocket<MaybeTlsStream<std::net::TcpStream>>;

fn io_loop(
    mut ws: Ws,
    rx: mpsc::Receiver<String>,
    pending: Arc<Mutex<HashMap<u64, Reply>>>,
    logs: Arc<Mutex<HashMap<String, Arc<PageLog>>>>,
    closed: Arc<AtomicBool>,
) {
    let fail_all = |pending: &Arc<Mutex<HashMap<u64, Reply>>>| {
        closed.store(true, Ordering::SeqCst);
        let all: Vec<Reply> = pending.lock().unwrap().drain().map(|(_, r)| r).collect();
        for r in all { r(Err("browser connection closed".into())); }
    };
    loop {
        loop {
            match rx.try_recv() {
                Ok(m) => {
                    if ws.send(Message::Text(m)).is_err() { fail_all(&pending); return; }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => { let _ = ws.close(None); return; }
            }
        }
        match ws.read() {
            Ok(Message::Text(t)) => dispatch(&t, &pending, &logs),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => { fail_all(&pending); return; }
        }
    }
}

fn dispatch(text: &str, pending: &Mutex<HashMap<u64, Reply>>, logs: &Mutex<HashMap<String, Arc<PageLog>>>) {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return };
    if let Some(id) = v["id"].as_u64() {
        let reply = pending.lock().unwrap().remove(&id);
        if let Some(r) = reply {
            match v.get("error") {
                Some(e) => r(Err(format!("CDP error: {e}"))),
                None => r(Ok(v["result"].clone())),
            }
        }
        return;
    }
    let (Some(method), Some(session)) = (v["method"].as_str(), v["sessionId"].as_str()) else { return };
    let log = logs.lock().unwrap().get(session).cloned();
    let Some(log) = log else { return };
    let p = &v["params"];
    match method {
        "Runtime.consoleAPICalled" => {
            let text = p["args"].as_array().map(|a| {
                a.iter().map(|x| match &x["value"] {
                    Value::String(s) => s.clone(),
                    Value::Null => x["description"].as_str().or(x["type"].as_str()).unwrap_or("").to_string(),
                    other => other.to_string(),
                }).collect::<Vec<_>>().join(" ")
            }).unwrap_or_default();
            log.console.lock().unwrap().push(ConsoleMessage { kind: p["type"].as_str().unwrap_or("log").to_string(), text });
        }
        "Runtime.exceptionThrown" => {
            let d = &p["exceptionDetails"];
            let msg = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("uncaught exception");
            log.errors.lock().unwrap().push(msg.to_string());
        }
        "Network.requestWillBeSent" => {
            log.network.lock().unwrap().push(NetworkEntry {
                id: p["requestId"].as_str().unwrap_or("").to_string(),
                method: p["request"]["method"].as_str().unwrap_or("").to_string(),
                url: p["request"]["url"].as_str().unwrap_or("").to_string(),
                status: None, mime: None, failed: None,
            });
        }
        "Network.responseReceived" => {
            let id = p["requestId"].as_str().unwrap_or("");
            if let Some(e) = log.network.lock().unwrap().iter_mut().rev().find(|e| e.id == id) {
                e.status = p["response"]["status"].as_u64().map(|s| s as u16);
                e.mime = p["response"]["mimeType"].as_str().map(String::from);
            }
        }
        "Network.loadingFailed" => {
            let id = p["requestId"].as_str().unwrap_or("");
            if let Some(e) = log.network.lock().unwrap().iter_mut().rev().find(|e| e.id == id) {
                e.failed = Some(p["errorText"].as_str().unwrap_or("failed").to_string());
            }
        }
        _ => {}
    }
}
