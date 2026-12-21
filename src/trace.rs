//! Failure traces: what the page looked like and what the test did, written next to the build output.
//!
//! One folder per test: `trace.html` (open it in a browser: steps, console, network, screenshot, DOM),
//! `trace.json` (the same data for tooling), `screenshot.png` and `page.html`.
use crate::{Page, Result};
use serde_json::json;
use std::path::{Path, PathBuf};

pub(crate) fn sanitize(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Write a trace for `page` into `<dir>/<test name>/` and return that folder.
pub(crate) fn write(dir: &Path, name: &str, outcome: &str, page: &Page) -> Result<PathBuf> {
    let out = dir.join(sanitize(name));
    std::fs::create_dir_all(&out)?;

    let url = page.url().unwrap_or_default();
    let title = page.title().unwrap_or_default();
    let html = page.content().unwrap_or_default();
    let shot = page.screenshot_bytes().ok();
    let steps = page.steps();
    let console = page.console_messages();
    let errors = page.page_errors();
    let network = page.network_log();

    let data = json!({
        "test": name,
        "outcome": outcome,
        "url": url,
        "title": title,
        "steps": steps.iter().map(|s| json!({"at_ms": s.at_ms, "action": s.action, "selector": s.selector, "took_ms": s.took_ms, "error": s.error})).collect::<Vec<_>>(),
        "console": console.iter().map(|m| json!({"kind": m.kind, "text": m.text})).collect::<Vec<_>>(),
        "page_errors": errors,
        "network": network.iter().map(|n| json!({"method": n.method, "url": n.url, "status": n.status, "mime": n.mime, "failed": n.failed})).collect::<Vec<_>>(),
    });
    std::fs::write(out.join("trace.json"), serde_json::to_string_pretty(&data)?)?;
    std::fs::write(out.join("page.html"), &html)?;
    if let Some(png) = &shot { std::fs::write(out.join("screenshot.png"), png)?; }

    let mut h = String::new();
    h.push_str("<!doctype html><meta charset=utf-8><title>sandwalker trace</title><style>\
      body{font:15px/1.5 system-ui,sans-serif;max-width:1000px;margin:2rem auto;padding:0 1rem;background:#140a05;color:#f3e9d2}\
      h1{font-size:1.4rem;margin-bottom:.2rem} h2{font-size:1.05rem;margin:2rem 0 .5rem;color:#f0802c}\
      table{border-collapse:collapse;width:100%;font-size:13px} td,th{border-bottom:1px solid #3a1d0d;padding:4px 8px;text-align:left;vertical-align:top}\
      .bad{color:#ff8a80}.ok{color:#8ee0a8} code,pre{font:12px/1.4 ui-monospace,monospace} pre{background:#1f1008;padding:1rem;overflow:auto;max-height:360px}\
      img{max-width:100%;border:1px solid #3a1d0d} .muted{color:#8a7a62}</style>");
    h.push_str(&format!("<h1>{}</h1>", esc(name)));
    h.push_str(&format!("<p class=\"{}\">{}</p>", if outcome == "passed" { "ok" } else { "bad" }, esc(outcome)));
    h.push_str(&format!("<p class=muted>{} &middot; {}</p>", esc(&title), esc(&url)));
    if let Some(png) = &shot {
        h.push_str(&format!("<h2>Screenshot at the end</h2><img alt=\"page at the end of the test\" src=\"data:image/png;base64,{}\">", base64(png)));
    }
    h.push_str("<h2>Steps</h2><table><tr><th>at</th><th>action</th><th>selector</th><th>took</th><th>result</th></tr>");
    for s in &steps {
        let res = match &s.error { Some(e) => format!("<span class=bad>{}</span>", esc(e)), None => "<span class=ok>ok</span>".into() };
        h.push_str(&format!("<tr><td>{} ms</td><td>{}</td><td><code>{}</code></td><td>{} ms</td><td>{}</td></tr>", s.at_ms, esc(&s.action), esc(&s.selector), s.took_ms, res));
    }
    h.push_str("</table>");
    h.push_str("<h2>Console</h2>");
    if console.is_empty() && errors.is_empty() { h.push_str("<p class=muted>nothing printed</p>"); }
    h.push_str("<table>");
    for m in &console { h.push_str(&format!("<tr><td>{}</td><td><code>{}</code></td></tr>", esc(&m.kind), esc(&m.text))); }
    for e in &errors { h.push_str(&format!("<tr><td class=bad>uncaught</td><td><code>{}</code></td></tr>", esc(e))); }
    h.push_str("</table><h2>Network</h2><table><tr><th>method</th><th>url</th><th>status</th></tr>");
    for n in &network {
        let st = match (&n.failed, n.status) { (Some(f), _) => format!("<span class=bad>{}</span>", esc(f)), (None, Some(s)) => s.to_string(), _ => "pending".into() };
        h.push_str(&format!("<tr><td>{}</td><td><code>{}</code></td><td>{}</td></tr>", esc(&n.method), esc(&n.url), st));
    }
    h.push_str(&format!("</table><h2>DOM at the end</h2><pre>{}</pre>", esc(&html)));
    std::fs::write(out.join("trace.html"), h)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hello"), "aGVsbG8=");
    }
    #[test] fn names_become_safe_folder_names() {
        assert_eq!(sanitize("tests::cart::adds an item"), "tests__cart__adds_an_item");
    }
}
