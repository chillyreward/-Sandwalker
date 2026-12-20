//! sandwalker: a tiny Playwright-style browser driver in Rust, speaking the Chrome DevTools Protocol.
//! Phase 0 scope: launch Chrome, open a page, navigate, evaluate JS, read the title, screenshot.
use serde_json::{json, Value};
use std::io::Read;
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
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
}

impl Browser {
    /// Launch headless Chrome. `exe` is the path to a Chrome/Chromium binary.
    pub fn launch(exe: &str) -> Result<Browser> {
        let port = 9333 + (std::process::id() % 500) as u16;
        let profile = std::env::temp_dir().join(format!("sandwalker-{}", std::process::id()));
        let child = Command::new(exe)
            .args(["--headless=new", "--no-sandbox", "--disable-gpu", &format!("--remote-debugging-port={port}"), &format!("--user-data-dir={}", profile.display()), "about:blank"])
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let ws_url = loop {
            if let Ok(resp) = ureq::get(&format!("http://127.0.0.1:{port}/json/version")).call() {
                let mut body = String::new();
                resp.into_reader().read_to_string(&mut body)?;
                let v: Value = serde_json::from_str(&body)?;
                if let Some(u) = v["webSocketDebuggerUrl"].as_str() { break u.to_string(); }
            }
            if Instant::now() > deadline { return Err("Chrome did not start in time".into()); }
            std::thread::sleep(Duration::from_millis(100));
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
        let mut p = Page { browser: self, session };
        p.send("Page.enable", json!({}))?;
        Ok(p)
    }

    pub fn close(mut self) { let _ = self.child.kill(); let _ = self.child.wait(); let _ = std::fs::remove_dir_all(&self.profile); }
}

impl<'a> Page<'a> {
    fn send(&mut self, method: &str, params: Value) -> Result<Value> {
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

    pub fn click(&mut self, selector: &str) -> Result<()> {
        let js = format!("(()=>{{const e=document.querySelector({});if(!e)return false;e.click();return true}})()", json!(selector));
        if self.evaluate(&js)? == json!(true) { Ok(()) } else { Err(format!("no element for {selector}").into()) }
    }

    pub fn text(&mut self, selector: &str) -> Result<String> {
        let js = format!("(()=>{{const e=document.querySelector({});return e?e.innerText:null}})()", json!(selector));
        self.evaluate(&js)?.as_str().map(String::from).ok_or_else(|| format!("no element for {selector}").into())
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
