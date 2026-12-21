//! sandwalker: a tiny Playwright-style browser driver in Rust, speaking the Chrome DevTools Protocol.
//!
//! * Phase 0: launch Chrome, open a page, navigate, evaluate JS, read the title, screenshot.
//! * Phase 1: locators with auto-waiting actions (click, fill, press, text, visibility), retrying expectations.
//! * Phase 2: one shared connection (many pages and isolated contexts, usable from many threads), console and
//!   network events, more selectors and actions, and an async API in [`asynch`].
mod bidi;
mod conn;
mod keys;
mod locator;
mod probe;
mod trace;
pub mod asynch;
pub mod runner;

pub use sandwalker_macros::test;

pub use conn::{ConsoleMessage, NetworkEntry};
pub use locator::Locator;

use conn::{Connection, PageLog};
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(crate) struct BrowserInner {
    pub(crate) conn: Connection,
    /// `None` when attached to a browser somebody else started.
    child: Mutex<Option<Child>>,
    profile: Option<std::path::PathBuf>,
}

/// Which browser engine to drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// Chrome, Chromium or Edge, over the Chrome DevTools Protocol.
    Chrome,
    /// Firefox, over WebDriver BiDi.
    Firefox,
}

impl Drop for BrowserInner {
    fn drop(&mut self) {
        if let Ok(mut c) = self.child.lock()
            && let Some(c) = c.as_mut()
        {
            let _ = c.kill();
            let _ = c.wait();
        }
        // The browser's helper processes can still be writing for a moment, so retry the cleanup briefly.
        if let Some(profile) = &self.profile {
            for _ in 0..10 {
                if std::fs::remove_dir_all(profile).is_ok() || !profile.exists() { break; }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// A running browser. Cheap to clone; Chrome exits when the last clone, page and context are dropped.
#[derive(Clone)]
pub struct Browser {
    pub(crate) inner: Arc<BrowserInner>,
}

/// One recorded action, kept so a failing test can show what happened.
#[derive(Debug, Clone)]
pub struct Step {
    /// Milliseconds since the page was created when the action started.
    pub at_ms: u64,
    pub action: String,
    pub selector: String,
    pub took_ms: u64,
    pub error: Option<String>,
}

pub struct Page {
    pub(crate) browser: Browser,
    pub(crate) session: String,
    pub(crate) target_id: String,
    pub(crate) timeout_ms: AtomicU64,
    pub(crate) log: Arc<PageLog>,
    pub(crate) steps: Arc<Mutex<Vec<Step>>>,
    pub(crate) started: Instant,
}

/// An isolated browser context: its own cookies, storage and cache, like a fresh incognito profile.
pub struct Context {
    browser: Browser,
    id: String,
}

static LAUNCHES: AtomicU64 = AtomicU64::new(0);

/// Quiet, offline defaults for the throwaway Firefox profile.
const FIREFOX_PREFS: &str = r#"user_pref("remote.active-protocols", 1);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("datareporting.healthreport.uploadEnabled", false);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.newtabpage.enabled", false);
user_pref("app.update.auto", false);
user_pref("app.update.enabled", false);
user_pref("extensions.autoDisableScopes", 14);
user_pref("network.captive-portal-service.enabled", false);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
"#;

impl Browser {
    /// Launch headless Chrome. `exe` is the path to a Chrome/Chromium binary.
    /// Each launch gets its own profile and an OS-chosen debugging port, so launches can run in parallel.
    pub fn launch(exe: &str) -> Result<Browser> {
        let n = LAUNCHES.fetch_add(1, Ordering::SeqCst);
        let profile = std::env::temp_dir().join(format!("sandwalker-{}-{}", std::process::id(), n));
        let child = Command::new(exe)
            .args(["--headless=new", "--no-sandbox", "--disable-gpu", "--remote-debugging-port=0", &format!("--user-data-dir={}", profile.display()), "about:blank"])
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        // From here on `BrowserInner::drop` cleans up Chrome and the profile, even on early errors.
        let deadline = Instant::now() + Duration::from_secs(20);
        let ws_url = loop {
            if let Ok(txt) = std::fs::read_to_string(profile.join("DevToolsActivePort")) {
                let mut lines = txt.lines();
                if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                    break format!("ws://127.0.0.1:{}{}", port.trim(), path.trim());
                }
            }
            if Instant::now() > deadline {
                let mut child = child;
                let _ = child.kill(); let _ = child.wait();
                let _ = std::fs::remove_dir_all(&profile);
                return Err("Chrome did not start in time".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let conn = match Connection::connect(&ws_url) {
            Ok(c) => c,
            Err(e) => {
                let mut child = child;
                let _ = child.kill(); let _ = child.wait();
                let _ = std::fs::remove_dir_all(&profile);
                return Err(e);
            }
        };
        Ok(Browser { inner: Arc::new(BrowserInner { conn, child: Mutex::new(Some(child)), profile: Some(profile) }) })
    }

    /// Launch the engine you ask for. `exe` is the path to its binary.
    pub fn launch_engine(engine: Engine, exe: &str) -> Result<Browser> {
        match engine {
            Engine::Chrome => Browser::launch(exe),
            Engine::Firefox => Browser::launch_firefox(exe),
        }
    }

    /// Launch headless Firefox with a throwaway profile and drive it over WebDriver BiDi.
    pub fn launch_firefox(exe: &str) -> Result<Browser> {
        let n = LAUNCHES.fetch_add(1, Ordering::SeqCst);
        let profile = std::env::temp_dir().join(format!("sandwalker-ff-{}-{}", std::process::id(), n));
        std::fs::create_dir_all(&profile)?;
        std::fs::write(profile.join("user.js"), FIREFOX_PREFS)?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let mut child = Command::new(exe)
            .args(["--headless", "--no-remote", "--profile", &profile.display().to_string(), "--remote-debugging-port", &port.to_string(), "about:blank"])
            .env("MOZ_HEADLESS", "1")
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let url = format!("ws://127.0.0.1:{port}/session");
        let deadline = Instant::now() + Duration::from_secs(30);
        let conn = loop {
            match Connection::connect_bidi(&url) {
                Ok(c) => break c,
                Err(e) if Instant::now() > deadline => {
                    let _ = child.kill(); let _ = child.wait();
                    let _ = std::fs::remove_dir_all(&profile);
                    return Err(format!("Firefox did not accept a WebDriver BiDi session in time: {e}").into());
                }
                Err(_) => std::thread::sleep(Duration::from_millis(150)),
            }
        };
        Ok(Browser { inner: Arc::new(BrowserInner { conn, child: Mutex::new(Some(child)), profile: Some(profile) }) })
    }

    /// Attach to a WebDriver BiDi endpoint that is already running, e.g. `ws://127.0.0.1:9222/session`.
    /// The browser is left running when this handle is dropped.
    pub fn connect_firefox(ws_url: &str) -> Result<Browser> {
        let conn = Connection::connect_bidi(ws_url)?;
        Ok(Browser { inner: Arc::new(BrowserInner { conn, child: Mutex::new(None), profile: None }) })
    }

    pub(crate) fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.inner.conn.call(method, params, None)
    }

    /// Open a page in the default context.
    pub fn new_page(&self) -> Result<Page> { self.page_in(None) }

    /// Create an isolated context (separate cookies and storage). Pages opened from it share nothing with others.
    pub fn new_context(&self) -> Result<Context> {
        let r = self.call("Target.createBrowserContext", json!({ "disposeOnDetach": false }))?;
        let id = r["browserContextId"].as_str().ok_or("no browserContextId")?.to_string();
        Ok(Context { browser: self.clone(), id })
    }

    fn page_in(&self, context: Option<&str>) -> Result<Page> {
        let mut params = json!({ "url": "about:blank" });
        if let Some(c) = context { params["browserContextId"] = json!(c); }
        let t = self.call("Target.createTarget", params)?;
        let target_id = t["targetId"].as_str().ok_or("no targetId")?.to_string();
        let a = self.call("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }))?;
        let session = a["sessionId"].as_str().ok_or("no sessionId")?.to_string();
        let page = Page::from_parts(self.clone(), session, target_id);
        for m in ["Page.enable", "Runtime.enable", "Network.enable"] { page.send(m, json!({}))?; }
        Ok(page)
    }
}

impl Context {
    pub fn new_page(&self) -> Result<Page> { self.browser.page_in(Some(&self.id)) }
}

impl Drop for Context {
    fn drop(&mut self) {
        let id = self.id.clone();
        self.browser.inner.conn.submit("Target.disposeBrowserContext", json!({ "browserContextId": id }), None, Box::new(|_| {}));
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let conn = &self.browser.inner.conn;
        conn.submit("Target.closeTarget", json!({ "targetId": self.target_id }), None, Box::new(|_| {}));
        conn.unregister_log(&self.session);
    }
}

impl Page {
    pub(crate) fn from_parts(browser: Browser, session: String, target_id: String) -> Page {
        let log = browser.inner.conn.register_log(&session);
        Page { browser, session, target_id, timeout_ms: AtomicU64::new(5000), log, steps: Arc::default(), started: Instant::now() }
    }

    pub(crate) fn send(&self, method: &str, params: Value) -> Result<Value> {
        self.browser.inner.conn.call(method, params, Some(&self.session))
    }

    /// Run `f` and record it as a step (used by locator actions and for traces).
    pub(crate) fn record<T>(&self, action: &str, selector: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let at = self.started.elapsed();
        let t0 = Instant::now();
        let r = f();
        self.steps.lock().unwrap().push(Step {
            at_ms: at.as_millis() as u64,
            action: action.into(),
            selector: selector.into(),
            took_ms: t0.elapsed().as_millis() as u64,
            error: r.as_ref().err().map(|e| e.to_string()),
        });
        r
    }

    /// Navigate and wait for the document to finish loading.
    pub fn goto(&self, url: &str) -> Result<()> {
        self.record("goto", url, || {
            let r = self.send("Page.navigate", json!({ "url": url }))?;
            if let Some(e) = r["errorText"].as_str() { return Err(format!("navigation to {url} failed: {e}").into()); }
            let start = Instant::now();
            loop {
                if self.evaluate("document.readyState")? == json!("complete") { return Ok(()); }
                if start.elapsed() > Duration::from_secs(30) { return Err("navigation timed out".into()); }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    }

    pub fn reload(&self) -> Result<()> {
        self.send("Page.reload", json!({}))?;
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        while self.evaluate("document.readyState")? != json!("complete") {
            if start.elapsed() > Duration::from_secs(30) { return Err("reload timed out".into()); }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    pub fn evaluate(&self, expr: &str) -> Result<Value> {
        let r = self.send("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true }))?;
        if let Some(ex) = r.get("exceptionDetails") { return Err(format!("JS error: {ex}").into()); }
        Ok(r["result"]["value"].clone())
    }

    pub fn title(&self) -> Result<String> { Ok(self.evaluate("document.title")?.as_str().unwrap_or("").to_string()) }
    pub fn url(&self) -> Result<String> { Ok(self.evaluate("location.href")?.as_str().unwrap_or("").to_string()) }
    /// The page's current HTML.
    pub fn content(&self) -> Result<String> { Ok(self.evaluate("document.documentElement.outerHTML")?.as_str().unwrap_or("").to_string()) }

    /// Default timeout for auto-waiting actions and expectations (5 s unless changed).
    pub fn set_default_timeout(&self, d: Duration) { self.timeout_ms.store(d.as_millis() as u64, Ordering::SeqCst); }
    pub fn default_timeout(&self) -> Duration { Duration::from_millis(self.timeout_ms.load(Ordering::SeqCst)) }

    /// A locator for `selector`: CSS, `css=...`, `text=...`, `role=button[name="Go"]`, `label=...`, `placeholder=...`.
    pub fn locator(&self, selector: &str) -> Locator<'_> { Locator::new(self, selector) }

    pub fn click(&self, selector: &str) -> Result<()> { self.locator(selector).click() }
    pub fn fill(&self, selector: &str, value: &str) -> Result<()> { self.locator(selector).fill(value) }
    pub fn text(&self, selector: &str) -> Result<String> { self.locator(selector).inner_text() }

    /// Everything the page printed with `console.*` since it opened (or since `clear_logs`).
    pub fn console_messages(&self) -> Vec<ConsoleMessage> { self.log.console.lock().unwrap().clone() }
    /// Uncaught exceptions thrown in the page.
    pub fn page_errors(&self) -> Vec<String> { self.log.errors.lock().unwrap().clone() }
    /// Every request the page made, with status once known.
    pub fn network_log(&self) -> Vec<NetworkEntry> { self.log.network.lock().unwrap().clone() }
    pub fn clear_logs(&self) {
        self.log.console.lock().unwrap().clear();
        self.log.errors.lock().unwrap().clear();
        self.log.network.lock().unwrap().clear();
    }

    /// Wait for a console message matching `pred`.
    pub fn wait_for_console(&self, what: &str, pred: impl Fn(&ConsoleMessage) -> bool) -> Result<ConsoleMessage> {
        let mut found = None;
        self.poll(&format!("console message {what}"), || {
            match self.console_messages().into_iter().find(|m| pred(m)) {
                Some(m) => { found = Some(m); Ok(Ok(())) }
                None => Ok(Err("not seen yet".into())),
            }
        })?;
        Ok(found.unwrap())
    }

    /// Wait for a request whose URL contains `url_part` to receive a response (or fail).
    pub fn wait_for_response(&self, url_part: &str) -> Result<NetworkEntry> {
        let mut found = None;
        self.poll(&format!("response from {url_part}"), || {
            let hit = self.network_log().into_iter().find(|e| e.url.contains(url_part) && (e.status.is_some() || e.failed.is_some()));
            match hit {
                Some(e) => { found = Some(e); Ok(Ok(())) }
                None => Ok(Err("no response yet".into())),
            }
        })?;
        Ok(found.unwrap())
    }

    /// Retry `check` until it returns `Ok(Ok(()))` or the page timeout passes.
    pub(crate) fn poll(&self, what: &str, mut check: impl FnMut() -> Result<std::result::Result<(), String>>) -> Result<()> {
        let start = Instant::now();
        loop {
            let last = match check()? { Ok(()) => return Ok(()), Err(why) => why };
            let timeout = self.default_timeout();
            if start.elapsed() >= timeout {
                return Err(format!("timeout {}ms waiting for {what}: {last}", timeout.as_millis()).into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn screenshot_bytes(&self) -> Result<Vec<u8>> {
        let r = self.send("Page.captureScreenshot", json!({ "format": "png" }))?;
        decode_b64(r["data"].as_str().ok_or("no screenshot data")?)
    }

    pub fn screenshot(&self, path: &str) -> Result<()> {
        std::fs::write(path, self.screenshot_bytes()?)?;
        Ok(())
    }

    /// Steps recorded so far (goto and every locator action).
    pub fn steps(&self) -> Vec<Step> { self.steps.lock().unwrap().clone() }
}

pub(crate) fn decode_b64(s: &str) -> Result<Vec<u8>> {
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
