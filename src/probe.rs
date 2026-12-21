//! The in-page selector engine and element probe, shared by the blocking and async locators.
//!
//! Selectors: plain CSS, `css=...`, `text=...` (case-insensitive, own text), `role=button[name="Go"]`,
//! `label=Email`, `placeholder=Search`.
use serde_json::{Value, json};

/// JS run in the page. `op` is one of: count, visible, text, value, attr, fill, select, focus, click-target.
pub(crate) const JS: &str = r##"(function(sel, nth, op, arg){
  function roleOf(e){
    const r = e.getAttribute('role'); if (r) return r;
    const t = e.tagName.toLowerCase();
    if (t === 'button') return 'button';
    if (t === 'a' && e.hasAttribute('href')) return 'link';
    if (/^h[1-6]$/.test(t)) return 'heading';
    if (t === 'input') { const ty = e.type || 'text';
      if (['button','submit','reset'].includes(ty)) return 'button';
      if (ty === 'checkbox') return 'checkbox'; if (ty === 'radio') return 'radio'; return 'textbox'; }
    if (t === 'textarea') return 'textbox';
    if (t === 'select') return 'combobox';
    if (t === 'img') return 'img';
    if (t === 'ul' || t === 'ol') return 'list';
    if (t === 'li') return 'listitem';
    if (t === 'nav') return 'navigation';
    return null;
  }
  function nameOf(e){
    return (e.getAttribute('aria-label') || (e.labels && e.labels[0] && e.labels[0].innerText)
      || e.innerText || e.value || e.getAttribute('alt') || e.getAttribute('title') || '').trim();
  }
  function all(){
    if (sel.startsWith('text=')) {
      const t = sel.slice(5).toLowerCase();
      return [...document.querySelectorAll('body *')].filter(e =>
        [...e.childNodes].some(n => n.nodeType === 3 && n.textContent.toLowerCase().includes(t)));
    }
    if (sel.startsWith('role=')) {
      const m = sel.slice(5).match(/^([\w-]+)(?:\[name=(?:"([^"]*)"|'([^']*)'|([^\]]*))\])?$/);
      if (!m) return [];
      const want = (m[2] ?? m[3] ?? m[4] ?? '').toLowerCase();
      return [...document.querySelectorAll('body *')].filter(e => roleOf(e) === m[1] && (!want || nameOf(e).toLowerCase().includes(want)));
    }
    if (sel.startsWith('label=')) {
      const t = sel.slice(6).toLowerCase();
      return [...document.querySelectorAll('input,textarea,select,[contenteditable]')].filter(e =>
        [...(e.labels || [])].some(l => l.innerText.toLowerCase().includes(t)) ||
        (e.getAttribute('aria-label') || '').toLowerCase().includes(t));
    }
    if (sel.startsWith('placeholder=')) {
      const t = sel.slice(12).toLowerCase();
      return [...document.querySelectorAll('[placeholder]')].filter(e => e.getAttribute('placeholder').toLowerCase().includes(t));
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
  if (op === 'select') {
    if (!(el instanceof HTMLSelectElement)) return {ok: false, fatal: true, why: 'element is not a <select>'};
    const o = [...el.options].find(o => o.value === arg || o.label === arg || o.text === arg);
    if (!o) return {ok: false, why: 'no option ' + JSON.stringify(arg)};
    el.value = o.value;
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
})"##;

pub(crate) fn expr(sel: &str, nth: i64, op: &str, arg: &Value) -> String {
    format!("({JS})({}, {}, {}, {})", json!(sel), nth, json!(op), arg)
}

pub(crate) enum Probe {
    Ok(Value),
    Retry(String),
    Fatal(String),
}

pub(crate) fn probe(v: &Value) -> Probe {
    if v["ok"] == json!(true) { return Probe::Ok(v.clone()); }
    let why = v["why"].as_str().unwrap_or("unknown").to_string();
    if v["fatal"] == json!(true) { Probe::Fatal(why) } else { Probe::Retry(why) }
}
