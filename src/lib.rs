//! sandwalker: a tiny Playwright-style browser driver in Rust, speaking the Chrome DevTools Protocol.
//! Phase 0: launch Chrome, open a page, navigate, evaluate JS, read the title, screenshot.
//! Phase 1: locators with auto-waiting actions (click, fill, press, text, visibility), retrying expectations.
mod keys;
mod locator;
pub use locator::Locator;

use serde_json::{json, Value};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Browser {
    child: Child,
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    profile: std::path::PathBuf,
}

pub struct Page<'a> {
    browser: &'a mut Browser,
    session: String,
    timeout: Duration,
}

static LAUNCHES: AtomicU64 = AtomicU64::new(0);

impl Browser {
    /// Launch headless Chrome. `exe` is the path to a Chrome/Chromium binary.
    /// Each launch gets its own profile and an OS-chosen debugging port, so launches can run in parallel.
    pub fn launch(exe: &str) -> Result<Browser> {
        let n = LAUNCHES.fetch_add(1, Ordering::SeqCst);
        let profile = std::env::temp_dir().join(format!("sandwalker-{}-{}", std::process::id(), n));
        let child = Command::new(exe)
            .args(["--headless=new", "--no-sandbox", "--disable-gpu", "--remote-debugging-port=0", &format!("--user-data-dir={}", profile.display()), "about:blank"])
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        let ws_url = loop {
            if let Ok(txt) = std::fs::read_to_string(profile.join("DevToolsActivePort")) {
                let mut lines = txt.lines();
                if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                    break format!("ws://127.0.0.1:{}{}", port.trim(), path.trim());
                }
            }
            if Instant::now() > deadline { return Err("Chrome did not start in time".into()); }
            std::thread::sleep(Duration::from_millis(50));
        };
        let (ws, _) = tungstenite::connect(ws_url)?;
        Ok(Browser { child, ws, next_id: 0, profile })
    }

    /// Send one CDP command and wait for its reply, discarding events.
    fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session { msg["sessionId"] = json!(s); }
        self.ws.send(Message::Text(msg.to_string()))?;
        loop {
            if let Message::Text(t) = self.ws.read()? {
                let v: Value = serde_json::from_str(&t)?;
                if v["id"] == id {
                    if let Some(e) = v.get("error") { return Err(format!("CDP error: {e}").into()); }
                    return Ok(v["result"].clone());
                }
            }
        }
    }

    pub fn new_page(&mut self) -> Result<Page<'_>> {
        let t = self.call("Target.createTarget", json!({ "url": "about:blank" }), None)?;
        let a = self.call("Target.attachToTarget", json!({ "targetId": t["targetId"], "flatten": true }), None)?;
        let session = a["sessionId"].as_str().ok_or("no sessionId")?.to_string();
        let mut p = Page { browser: self, session, timeout: Duration::from_secs(5) };
        p.send("Page.enable", json!({}))?;
        Ok(p)
    }

    pub fn close(self) { drop(self); }
}

impl Drop for Browser {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); let _ = std::fs::remove_dir_all(&self.profile); }
}

impl<'a> Page<'a> {
    pub(crate) fn send(&mut self, method: &str, params: Value) -> Result<Value> {
        let s = self.session.clone();
        self.browser.call(method, params, Some(&s))
    }

    /// Navigate and wait for the document to finish loading.
    pub fn goto(&mut self, url: &str) -> Result<()> {
        self.send("Page.navigate", json!({ "url": url }))?;
        let start = Instant::now();
        loop {
            let ready = self.evaluate("document.readyState")?;
            if ready == json!("complete") { return Ok(()); }
            if start.elapsed() > Duration::from_secs(30) { return Err("navigation timed out".into()); }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn evaluate(&mut self, expr: &str) -> Result<Value> {
        let r = self.send("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true }))?;
        if let Some(ex) = r.get("exceptionDetails") { return Err(format!("JS error: {ex}").into()); }
        Ok(r["result"]["value"].clone())
    }

    pub fn title(&mut self) -> Result<String> { Ok(self.evaluate("document.title")?.as_str().unwrap_or("").to_string()) }

    /// Default timeout for auto-waiting actions and expectations (5 s unless changed).
    pub fn set_default_timeout(&mut self, d: Duration) { self.timeout = d; }
    pub fn default_timeout(&self) -> Duration { self.timeout }

    /// A locator for `selector`: plain CSS, `css=...`, or `text=...` (case-insensitive, own text).
    pub fn locator(&mut self, selector: &str) -> Locator<'_, 'a> { Locator::new(self, selector) }

    /// Wait for an auto-waiting click. Shortcut for `page.locator(sel).click()`.
    pub fn click(&mut self, selector: &str) -> Result<()> { self.locator(selector).click() }
    pub fn fill(&mut self, selector: &str, value: &str) -> Result<()> { self.locator(selector).fill(value) }
    pub fn text(&mut self, selector: &str) -> Result<String> { self.locator(selector).inner_text() }

    /// Retry `check` until it returns `Ok(true)` or the page timeout passes.
    pub(crate) fn poll<F: FnMut(&mut Self) -> Result<std::result::Result<(), String>>>(&mut self, what: &str, mut check: F) -> Result<()> {
        let start = Instant::now();
        loop {
            let last = match check(self)? { Ok(()) => return Ok(()), Err(why) => why };
            if start.elapsed() >= self.timeout {
                return Err(format!("timeout {}ms waiting for {what}: {last}", self.timeout.as_millis()).into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn screenshot(&mut self, path: &str) -> Result<()> {
        let r = self.send("Page.captureScreenshot", json!({ "format": "png" }))?;
        let b64 = r["data"].as_str().ok_or("no screenshot data")?;
        std::fs::write(path, decode_b64(b64)?)?;
        Ok(())
    }
}

fn decode_b64(s: &str) -> Result<Vec<u8>> {
    let val = |c: u8| -> Option<u32> { match c { b'A'..=b'Z' => Some((c - b'A') as u32), b'a'..=b'z' => Some((c - b'a') as u32 + 26), b'0'..=b'9' => Some((c - b'0') as u32 + 52), b'+' => Some(62), b'/' => Some(63), _ => None } };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0);
    for c in s.bytes() { if let Some(v) = val(c) { buf = (buf << 6) | v; bits += 6; if bits >= 8 { bits -= 8; out.push((buf >> bits) as u8); buf &= (1 << bits) - 1; } } }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::decode_b64;
    #[test] fn b64() { assert_eq!(decode_b64("aGVsbG8=").unwrap(), b"hello"); }
}
