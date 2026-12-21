//! Locators: lazily resolved element handles with auto-waiting actions.
//!
//! A locator only stores a selector. Every action re-resolves it, then waits until the element
//! is attached, visible, enabled and not covered by something else, retrying every 50 ms until
//! the page timeout. This mirrors Playwright's actionability checks, in a much smaller form.
use crate::{keys, Page, Result};
use serde_json::{json, Value};

/// JS run in the page. `op` is one of: probe, click-target, fill, text, value, attr, count, hidden.
const JS: &str = r#"(function(sel, nth, op, arg){
  function all(){
    if (sel.startsWith('text=')) {
      const t = sel.slice(5).toLowerCase();
      return [...document.querySelectorAll('body *')].filter(e =>
        [...e.childNodes].some(n => n.nodeType === 3 && n.textContent.toLowerCase().includes(t)));
    }
    return [...document.querySelectorAll(sel.startsWith('css=') ? sel.slice(4) : sel)];
  }
  const els = all();
  if (op === 'count') return {ok: true, value: els.length};
  const el = els[nth < 0 ? els.length + nth : nth];
  if (!el) return {ok: false, why: 'no element matches ' + sel};
  const r = el.getBoundingClientRect();
  const cs = getComputedStyle(el);
  const visible = r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none' && +cs.opacity > 0;
  if (op === 'visible') return {ok: true, value: visible};
  if (op === 'text') return {ok: true, value: el.innerText ?? el.textContent};
  if (op === 'value') return {ok: true, value: el.value ?? null};
  if (op === 'attr') return {ok: true, value: el.getAttribute(arg)};
  if (!visible) return {ok: false, why: 'element is not visible'};
  if (el.disabled) return {ok: false, why: 'element is disabled'};
  if (op === 'fill') {
    if (!(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el.isContentEditable))
      return {ok: false, fatal: true, why: 'element is not an input, textarea or editable'};
    if (el.readOnly) return {ok: false, why: 'element is read-only'};
    el.focus();
    if (el.isContentEditable) { el.textContent = arg; }
    else {
      const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, arg);
    }
    el.dispatchEvent(new Event('input', {bubbles: true}));
    el.dispatchEvent(new Event('change', {bubbles: true}));
    return {ok: true};
  }
  if (op === 'focus') { el.focus(); return {ok: true}; }
  // click-target: scroll into view, then make sure nothing covers the click point
  el.scrollIntoView({block: 'center', inline: 'center'});
  const b = el.getBoundingClientRect();
  const x = b.left + b.width / 2, y = b.top + b.height / 2;
  const top = document.elementFromPoint(x, y);
  if (!top || !(top === el || el.contains(top)))
    return {ok: false, why: 'another element covers the click point'};
  return {ok: true, x, y};
})"#;

pub struct Locator<'p, 'a> {
    page: &'p mut Page<'a>,
    selector: String,
    nth: i64,
}

impl<'p, 'a> Locator<'p, 'a> {
    pub(crate) fn new(page: &'p mut Page<'a>, selector: &str) -> Self {
        Locator { page, selector: selector.to_string(), nth: 0 }
    }

    /// Pick the nth match (0-based; negative counts from the end).
    pub fn nth(mut self, n: i64) -> Self { self.nth = n; self }
    pub fn first(self) -> Self { self.nth(0) }
    pub fn last(self) -> Self { self.nth(-1) }

    fn run(&mut self, op: &str, arg: Value) -> Result<Value> {
        let expr = format!("({JS})({}, {}, {}, {})", json!(self.selector), self.nth, json!(op), arg);
        self.page.evaluate(&expr)
    }

    /// Run `op` repeatedly until it reports ok; `fatal` results fail immediately.
    fn wait_op(&mut self, what: &str, op: &str, arg: Value) -> Result<Value> {
        let mut out = Value::Null;
        let sel = self.selector.clone();
        let nth = self.nth;
        let label = format!("{what} {sel}");
        self.page.poll(&label, |p| {
            let expr = format!("({JS})({}, {}, {}, {})", json!(sel), nth, json!(op), arg);
            let v = p.evaluate(&expr)?;
            if v["ok"] == json!(true) { out = v; return Ok(Ok(())); }
            if v["fatal"] == json!(true) { return Err(v["why"].as_str().unwrap_or("failed").to_string().into()); }
            Ok(Err(v["why"].as_str().unwrap_or("unknown").to_string()))
        })?;
        Ok(out)
    }

    /// Wait until the element is actionable, then click its centre with a real mouse event.
    pub fn click(&mut self) -> Result<()> {
        let v = self.wait_op("click on", "click-target", json!(null))?;
        let (x, y) = (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
        self.page.send("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y}))?;
        self.page.send("Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1}))?;
        self.page.send("Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1}))?;
        Ok(())
    }

    /// Replace the value of an input, textarea or contenteditable element.
    pub fn fill(&mut self, value: &str) -> Result<()> {
        self.wait_op("fill", "fill", json!(value)).map(|_| ())
    }

    /// Focus the element and press one key such as `Enter`, `Tab`, `ArrowDown` or `a`.
    pub fn press(&mut self, key: &str) -> Result<()> {
        let (k, code, vk, text) = keys::lookup(key).ok_or_else(|| format!("unknown key {key}"))?;
        self.wait_op("focus", "focus", json!(null))?;
        let mut down = json!({"type": if text.is_some() { "keyDown" } else { "rawKeyDown" }, "key": k, "code": code, "windowsVirtualKeyCode": vk});
        if let Some(t) = &text { down["text"] = json!(t); }
        self.page.send("Input.dispatchKeyEvent", down)?;
        self.page.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk}))?;
        Ok(())
    }

    /// Wait for the element to exist, then read its visible text.
    pub fn inner_text(&mut self) -> Result<String> {
        let v = self.wait_op("read text of", "text", json!(null))?;
        Ok(v["value"].as_str().unwrap_or("").to_string())
    }

    pub fn input_value(&mut self) -> Result<String> {
        let v = self.wait_op("read value of", "value", json!(null))?;
        Ok(v["value"].as_str().unwrap_or("").to_string())
    }

    pub fn get_attribute(&mut self, name: &str) -> Result<Option<String>> {
        let v = self.wait_op("read attribute of", "attr", json!(name))?;
        Ok(v["value"].as_str().map(String::from))
    }

    /// Number of matching elements right now (does not wait).
    pub fn count(&mut self) -> Result<usize> {
        Ok(self.run("count", json!(null))?["value"].as_u64().unwrap_or(0) as usize)
    }

    /// True if the element exists and is visible right now (does not wait).
    pub fn is_visible(&mut self) -> Result<bool> {
        let v = self.run("visible", json!(null))?;
        Ok(v["ok"] == json!(true) && v["value"] == json!(true))
    }

    /// Wait until the element is attached and visible.
    pub fn wait_for(&mut self) -> Result<()> {
        let sel = self.selector.clone();
        let nth = self.nth;
        self.page.poll(&format!("{sel} to be visible"), |p| {
            let v = p.evaluate(&format!("({JS})({}, {}, 'visible', null)", json!(sel), nth))?;
            if v["ok"] == json!(true) && v["value"] == json!(true) { Ok(Ok(())) } else { Ok(Err("not visible yet".into())) }
        })
    }

    /// Retrying assertion: the element's text must contain `expected`.
    pub fn expect_text(&mut self, expected: &str) -> Result<()> {
        let sel = self.selector.clone();
        let nth = self.nth;
        let want = expected.to_string();
        self.page.poll(&format!("{sel} to contain text {want:?}"), |p| {
            let v = p.evaluate(&format!("({JS})({}, {}, 'text', null)", json!(sel), nth))?;
            match v["value"].as_str() {
                Some(t) if t.contains(&want) => Ok(Ok(())),
                Some(t) => Ok(Err(format!("text was {t:?}"))),
                None => Ok(Err(v["why"].as_str().unwrap_or("no element").to_string())),
            }
        })
    }

    /// Retrying assertion: the element must have exactly `n` matches.
    pub fn expect_count(&mut self, n: usize) -> Result<()> {
        let sel = self.selector.clone();
        self.page.poll(&format!("{sel} to match {n} elements"), |p| {
            let v = p.evaluate(&format!("({JS})({}, 0, 'count', null)", json!(sel)))?;
            let got = v["value"].as_u64().unwrap_or(0) as usize;
            if got == n { Ok(Ok(())) } else { Ok(Err(format!("found {got}"))) }
        })
    }
}
