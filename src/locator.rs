//! Locators: lazily resolved element handles with auto-waiting actions.
//!
//! A locator only stores a selector. Every action re-resolves it, then waits until the element
//! is attached, visible, enabled and not covered by something else, retrying every 50 ms until
//! the page timeout. This mirrors Playwright's actionability checks, in a much smaller form.
use crate::probe::{self, Probe};
use crate::{Page, Result, keys};
use serde_json::{Value, json};

pub struct Locator<'p> {
    page: &'p Page,
    selector: String,
    nth: i64,
}

impl<'p> Locator<'p> {
    pub(crate) fn new(page: &'p Page, selector: &str) -> Self {
        Locator { page, selector: selector.to_string(), nth: 0 }
    }

    /// Pick the nth match (0-based; negative counts from the end).
    pub fn nth(mut self, n: i64) -> Self { self.nth = n; self }
    pub fn first(self) -> Self { self.nth(0) }
    pub fn last(self) -> Self { self.nth(-1) }

    fn run(&self, op: &str, arg: Value) -> Result<Value> {
        self.page.evaluate(&probe::expr(&self.selector, self.nth, op, &arg))
    }

    /// Run `op` repeatedly until it reports ok; `fatal` results fail immediately.
    fn wait_op(&self, what: &str, op: &str, arg: Value) -> Result<Value> {
        let mut out = Value::Null;
        let e = probe::expr(&self.selector, self.nth, op, &arg);
        self.page.poll(&format!("{what} {}", self.selector), || {
            match probe::probe(&self.page.evaluate(&e)?) {
                Probe::Ok(v) => { out = v; Ok(Ok(())) }
                Probe::Retry(why) => Ok(Err(why)),
                Probe::Fatal(why) => Err(why.into()),
            }
        })?;
        Ok(out)
    }

    fn rec<T>(&self, action: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.page.record(action, &self.selector, f)
    }

    fn move_mouse(&self, x: f64, y: f64) -> Result<()> {
        self.page.send("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y})).map(|_| ())
    }

    /// Wait until the element is actionable, then click its centre with a real mouse event.
    pub fn click(&self) -> Result<()> {
        self.rec("click", || {
            let v = self.wait_op("click on", "click-target", json!(null))?;
            let (x, y) = (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
            self.move_mouse(x, y)?;
            self.page.send("Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1}))?;
            self.page.send("Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1}))?;
            Ok(())
        })
    }

    /// Move the mouse over the element (fires hover styles and `mouseover` handlers).
    pub fn hover(&self) -> Result<()> {
        self.rec("hover", || {
            let v = self.wait_op("hover over", "click-target", json!(null))?;
            self.move_mouse(v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0))
        })
    }

    /// Replace the value of an input, textarea or contenteditable element.
    pub fn fill(&self, value: &str) -> Result<()> {
        self.rec("fill", || self.wait_op("fill", "fill", json!(value)).map(|_| ()))
    }

    /// Choose an `<option>` of a `<select>` by value or visible label.
    pub fn select_option(&self, option: &str) -> Result<()> {
        self.rec("select_option", || self.wait_op("select option in", "select", json!(option)).map(|_| ()))
    }

    /// Focus the element and press one key such as `Enter`, `Tab`, `ArrowDown` or `a`.
    pub fn press(&self, key: &str) -> Result<()> {
        self.rec("press", || {
            let (k, code, vk, text) = keys::lookup(key).ok_or_else(|| format!("unknown key {key}"))?;
            self.wait_op("focus", "focus", json!(null))?;
            let mut down = json!({"type": if text.is_some() { "keyDown" } else { "rawKeyDown" }, "key": k, "code": code, "windowsVirtualKeyCode": vk});
            if let Some(t) = &text { down["text"] = json!(t); }
            self.page.send("Input.dispatchKeyEvent", down)?;
            self.page.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk}))?;
            Ok(())
        })
    }

    /// Wait for the element to exist, then read its visible text.
    pub fn inner_text(&self) -> Result<String> {
        let v = self.wait_op("read text of", "text", json!(null))?;
        Ok(v["value"].as_str().unwrap_or("").to_string())
    }

    pub fn input_value(&self) -> Result<String> {
        let v = self.wait_op("read value of", "value", json!(null))?;
        Ok(v["value"].as_str().unwrap_or("").to_string())
    }

    pub fn get_attribute(&self, name: &str) -> Result<Option<String>> {
        let v = self.wait_op("read attribute of", "attr", json!(name))?;
        Ok(v["value"].as_str().map(String::from))
    }

    /// Number of matching elements right now (does not wait).
    pub fn count(&self) -> Result<usize> {
        Ok(self.run("count", json!(null))?["value"].as_u64().unwrap_or(0) as usize)
    }

    /// True if the element exists and is visible right now (does not wait).
    pub fn is_visible(&self) -> Result<bool> {
        let v = self.run("visible", json!(null))?;
        Ok(v["ok"] == json!(true) && v["value"] == json!(true))
    }

    /// Wait until the element is attached and visible.
    pub fn wait_for(&self) -> Result<()> {
        self.rec("wait_for", || {
            self.page.poll(&format!("{} to be visible", self.selector), || {
                let v = self.run("visible", json!(null))?;
                if v["ok"] == json!(true) && v["value"] == json!(true) { Ok(Ok(())) } else { Ok(Err("not visible yet".into())) }
            })
        })
    }

    /// Retrying assertion: the element's text must contain `expected`.
    pub fn expect_text(&self, expected: &str) -> Result<()> {
        self.rec("expect_text", || {
            self.page.poll(&format!("{} to contain text {expected:?}", self.selector), || {
                let v = self.run("text", json!(null))?;
                match v["value"].as_str() {
                    Some(t) if t.contains(expected) => Ok(Ok(())),
                    Some(t) => Ok(Err(format!("text was {t:?}"))),
                    None => Ok(Err(v["why"].as_str().unwrap_or("no element").to_string())),
                }
            })
        })
    }

    /// Retrying assertion: the selector must have exactly `n` matches.
    pub fn expect_count(&self, n: usize) -> Result<()> {
        self.rec("expect_count", || {
            self.page.poll(&format!("{} to match {n} elements", self.selector), || {
                let got = self.count()?;
                if got == n { Ok(Ok(())) } else { Ok(Err(format!("found {got}"))) }
            })
        })
    }
}
