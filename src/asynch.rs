//! The async API. Same shape as the blocking one, but every call awaits instead of blocking a thread,
//! so one task can drive several pages at once (`tokio::join!`, `tokio::spawn`).
//!
//! It shares the connection and browser with the blocking API: [`Browser::blocking`] and
//! [`Page::blocking`] give you the other flavour when you need it.
use crate::probe::{self, Probe};
use crate::{ConsoleMessage, NetworkEntry, Result, Step, keys};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A running browser (cheap to clone). Chrome exits when the last clone, page and context are dropped.
#[derive(Clone)]
pub struct Browser(crate::Browser);

/// An isolated browser context (own cookies and storage).
pub struct Context {
    ctx: crate::Context,
}

/// An async page. Cheap to clone (all clones are the same page), and `Send + Sync`.
#[derive(Clone)]
pub struct Page {
    inner: Arc<crate::Page>,
}

impl Browser {
    /// Launch headless Chrome without blocking the async runtime.
    pub async fn launch(exe: &str) -> Result<Browser> {
        let exe = exe.to_string();
        let b = tokio::task::spawn_blocking(move || crate::Browser::launch(&exe)).await.map_err(|e| e.to_string())??;
        Ok(Browser(b))
    }

    /// Launch headless Firefox (WebDriver BiDi) without blocking the async runtime.
    pub async fn launch_firefox(exe: &str) -> Result<Browser> {
        let exe = exe.to_string();
        let b = tokio::task::spawn_blocking(move || crate::Browser::launch_firefox(&exe)).await.map_err(|e| e.to_string())??;
        Ok(Browser(b))
    }

    /// Attach to a WebDriver BiDi endpoint that is already running.
    pub async fn connect_firefox(ws_url: &str) -> Result<Browser> {
        let url = ws_url.to_string();
        let b = tokio::task::spawn_blocking(move || crate::Browser::connect_firefox(&url)).await.map_err(|e| e.to_string())??;
        Ok(Browser(b))
    }

    pub fn blocking(&self) -> &crate::Browser { &self.0 }

    pub async fn new_page(&self) -> Result<Page> { self.page_in(None).await }

    pub async fn new_context(&self) -> Result<Context> {
        let r = self.0.inner.conn.call_async("Target.createBrowserContext", json!({ "disposeOnDetach": false }), None).await?;
        let id = r["browserContextId"].as_str().ok_or("no browserContextId")?.to_string();
        Ok(Context { ctx: crate::Context { browser: self.0.clone(), id } })
    }

    async fn page_in(&self, context: Option<&str>) -> Result<Page> {
        let conn = &self.0.inner.conn;
        let mut params = json!({ "url": "about:blank" });
        if let Some(c) = context { params["browserContextId"] = json!(c); }
        let t = conn.call_async("Target.createTarget", params, None).await?;
        let target_id = t["targetId"].as_str().ok_or("no targetId")?.to_string();
        let a = conn.call_async("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None).await?;
        let session = a["sessionId"].as_str().ok_or("no sessionId")?.to_string();
        let page = Page { inner: Arc::new(crate::Page::from_parts(self.0.clone(), session, target_id)) };
        for m in ["Page.enable", "Runtime.enable", "Network.enable"] { page.send(m, json!({})).await?; }
        Ok(page)
    }
}

impl Context {
    pub async fn new_page(&self) -> Result<Page> { Browser(self.ctx.browser.clone()).page_in(Some(&self.ctx.id)).await }
}

impl Page {
    pub fn blocking(&self) -> &crate::Page { &self.inner }

    pub(crate) fn from_sync(inner: Arc<crate::Page>) -> Page { Page { inner } }

    pub async fn send(&self, method: &str, params: Value) -> Result<Value> {
        self.inner.browser.inner.conn.call_async(method, params, Some(&self.inner.session)).await
    }

    async fn record<T>(&self, action: &str, selector: &str, fut: impl Future<Output = Result<T>>) -> Result<T> {
        let at = self.inner.started.elapsed();
        let t0 = Instant::now();
        let r = fut.await;
        self.inner.steps.lock().unwrap().push(Step {
            at_ms: at.as_millis() as u64,
            action: action.into(),
            selector: selector.into(),
            took_ms: t0.elapsed().as_millis() as u64,
            error: r.as_ref().err().map(|e| e.to_string()),
        });
        r
    }

    /// Retry `check` until it yields `Ok(Ok(value))` or the page timeout passes.
    async fn poll<T, F, Fut>(&self, what: &str, mut check: F) -> Result<T>
    where F: FnMut() -> Fut, Fut: Future<Output = Result<std::result::Result<T, String>>> {
        let start = Instant::now();
        loop {
            let last = match check().await? { Ok(v) => return Ok(v), Err(why) => why };
            let timeout = self.inner.default_timeout();
            if start.elapsed() >= timeout {
                return Err(format!("timeout {}ms waiting for {what}: {last}", timeout.as_millis()).into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn goto(&self, url: &str) -> Result<()> {
        self.record("goto", url, async {
            let r = self.send("Page.navigate", json!({ "url": url })).await?;
            if let Some(e) = r["errorText"].as_str() { return Err(format!("navigation to {url} failed: {e}").into()); }
            let start = Instant::now();
            loop {
                if self.evaluate("document.readyState").await? == json!("complete") { return Ok(()); }
                if start.elapsed() > Duration::from_secs(30) { return Err("navigation timed out".into()); }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await
    }

    pub async fn evaluate(&self, expr: &str) -> Result<Value> {
        let r = self.send("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await?;
        if let Some(ex) = r.get("exceptionDetails") { return Err(format!("JS error: {ex}").into()); }
        Ok(r["result"]["value"].clone())
    }

    pub async fn title(&self) -> Result<String> { Ok(self.evaluate("document.title").await?.as_str().unwrap_or("").to_string()) }
    pub async fn url(&self) -> Result<String> { Ok(self.evaluate("location.href").await?.as_str().unwrap_or("").to_string()) }
    pub async fn content(&self) -> Result<String> { Ok(self.evaluate("document.documentElement.outerHTML").await?.as_str().unwrap_or("").to_string()) }

    pub async fn screenshot_bytes(&self) -> Result<Vec<u8>> {
        let r = self.send("Page.captureScreenshot", json!({ "format": "png" })).await?;
        crate::decode_b64(r["data"].as_str().ok_or("no screenshot data")?)
    }

    pub async fn screenshot(&self, path: &str) -> Result<()> {
        std::fs::write(path, self.screenshot_bytes().await?)?;
        Ok(())
    }

    pub fn set_default_timeout(&self, d: Duration) { self.inner.set_default_timeout(d); }
    pub fn locator(&self, selector: &str) -> Locator<'_> { Locator { page: self, selector: selector.to_string(), nth: 0 } }

    pub fn console_messages(&self) -> Vec<ConsoleMessage> { self.inner.console_messages() }
    pub fn page_errors(&self) -> Vec<String> { self.inner.page_errors() }
    pub fn network_log(&self) -> Vec<NetworkEntry> { self.inner.network_log() }
    pub fn clear_logs(&self) { self.inner.clear_logs() }
    pub fn steps(&self) -> Vec<Step> { self.inner.steps() }

    pub async fn wait_for_console(&self, what: &str, pred: impl Fn(&ConsoleMessage) -> bool) -> Result<ConsoleMessage> {
        let pred = &pred;
        self.poll(&format!("console message {what}"), || async move {
            Ok(self.console_messages().into_iter().find(|m| pred(m)).ok_or_else(|| "not seen yet".to_string()))
        }).await
    }

    pub async fn wait_for_response(&self, url_part: &str) -> Result<NetworkEntry> {
        self.poll(&format!("response from {url_part}"), || async move {
            Ok(self.network_log().into_iter()
                .find(|e| e.url.contains(url_part) && (e.status.is_some() || e.failed.is_some()))
                .ok_or_else(|| "no response yet".to_string()))
        }).await
    }
}

pub struct Locator<'p> {
    page: &'p Page,
    selector: String,
    nth: i64,
}

impl Locator<'_> {
    pub fn nth(mut self, n: i64) -> Self { self.nth = n; self }
    pub fn first(self) -> Self { self.nth(0) }
    pub fn last(self) -> Self { self.nth(-1) }

    async fn run(&self, op: &str, arg: Value) -> Result<Value> {
        self.page.evaluate(&probe::expr(&self.selector, self.nth, op, &arg)).await
    }

    async fn wait_op(&self, what: &str, op: &str, arg: Value) -> Result<Value> {
        let e = probe::expr(&self.selector, self.nth, op, &arg);
        let (page, e) = (self.page, &e);
        self.page.poll(&format!("{what} {}", self.selector), || async move {
            match probe::probe(&page.evaluate(e).await?) {
                Probe::Ok(v) => Ok(Ok(v)),
                Probe::Retry(why) => Ok(Err(why)),
                Probe::Fatal(why) => Err(why.into()),
            }
        }).await
    }

    async fn move_mouse(&self, x: f64, y: f64) -> Result<()> {
        self.page.send("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y})).await.map(|_| ())
    }

    pub async fn click(&self) -> Result<()> {
        self.page.record("click", &self.selector, async {
            let v = self.wait_op("click on", "click-target", json!(null)).await?;
            let (x, y) = (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
            self.move_mouse(x, y).await?;
            self.page.send("Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1})).await?;
            self.page.send("Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1})).await?;
            Ok(())
        }).await
    }

    pub async fn hover(&self) -> Result<()> {
        self.page.record("hover", &self.selector, async {
            let v = self.wait_op("hover over", "click-target", json!(null)).await?;
            self.move_mouse(v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0)).await
        }).await
    }

    pub async fn fill(&self, value: &str) -> Result<()> {
        self.page.record("fill", &self.selector, async { self.wait_op("fill", "fill", json!(value)).await.map(|_| ()) }).await
    }

    pub async fn select_option(&self, option: &str) -> Result<()> {
        self.page.record("select_option", &self.selector, async { self.wait_op("select option in", "select", json!(option)).await.map(|_| ()) }).await
    }

    pub async fn press(&self, key: &str) -> Result<()> {
        self.page.record("press", &self.selector, async {
            let (k, code, vk, text) = keys::lookup(key).ok_or_else(|| format!("unknown key {key}"))?;
            self.wait_op("focus", "focus", json!(null)).await?;
            let mut down = json!({"type": if text.is_some() { "keyDown" } else { "rawKeyDown" }, "key": k, "code": code, "windowsVirtualKeyCode": vk});
            if let Some(t) = &text { down["text"] = json!(t); }
            self.page.send("Input.dispatchKeyEvent", down).await?;
            self.page.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk})).await?;
            Ok(())
        }).await
    }

    pub async fn inner_text(&self) -> Result<String> {
        Ok(self.wait_op("read text of", "text", json!(null)).await?["value"].as_str().unwrap_or("").to_string())
    }

    pub async fn input_value(&self) -> Result<String> {
        Ok(self.wait_op("read value of", "value", json!(null)).await?["value"].as_str().unwrap_or("").to_string())
    }

    pub async fn get_attribute(&self, name: &str) -> Result<Option<String>> {
        Ok(self.wait_op("read attribute of", "attr", json!(name)).await?["value"].as_str().map(String::from))
    }

    pub async fn count(&self) -> Result<usize> {
        Ok(self.run("count", json!(null)).await?["value"].as_u64().unwrap_or(0) as usize)
    }

    pub async fn is_visible(&self) -> Result<bool> {
        let v = self.run("visible", json!(null)).await?;
        Ok(v["ok"] == json!(true) && v["value"] == json!(true))
    }

    pub async fn wait_for(&self) -> Result<()> {
        self.page.record("wait_for", &self.selector, async {
            self.page.poll(&format!("{} to be visible", self.selector), || async move {
                let v = self.run("visible", json!(null)).await?;
                Ok(if v["ok"] == json!(true) && v["value"] == json!(true) { Ok(()) } else { Err("not visible yet".to_string()) })
            }).await
        }).await
    }

    pub async fn expect_text(&self, expected: &str) -> Result<()> {
        self.page.record("expect_text", &self.selector, async {
            self.page.poll(&format!("{} to contain text {expected:?}", self.selector), || async move {
                let v = self.run("text", json!(null)).await?;
                Ok(match v["value"].as_str() {
                    Some(t) if t.contains(expected) => Ok(()),
                    Some(t) => Err(format!("text was {t:?}")),
                    None => Err(v["why"].as_str().unwrap_or("no element").to_string()),
                })
            }).await
        }).await
    }

    pub async fn expect_count(&self, n: usize) -> Result<()> {
        self.page.record("expect_count", &self.selector, async {
            self.page.poll(&format!("{} to match {n} elements", self.selector), || async move {
                let got = self.count().await?;
                Ok(if got == n { Ok(()) } else { Err(format!("found {got}")) })
            }).await
        }).await
    }
}
