//! Live Firefox checks. They run when a Firefox binary is available (`FIREFOX=/path/to/firefox`, or `firefox`
//! on PATH) and are skipped otherwise. CI runs them on ubuntu-latest, which ships Firefox.
//!
//! Pages are served from a tiny localhost server rather than `data:` URLs, because top-level `data:` navigation
//! is the kind of thing browsers treat differently.
use sandwalker::{Browser, Result};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn firefox() -> Option<String> {
    if let Ok(p) = std::env::var("FIREFOX") { return Some(p); }
    std::process::Command::new("firefox").arg("--version").output().ok().map(|_| "firefox".to_string())
}

static PAGES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Register `html` and return its URL.
fn page(html: &str) -> String {
    static BASE: OnceLock<String> = OnceLock::new();
    let base = BASE.get_or_init(|| {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let found = PAGES.lock().unwrap().as_ref().and_then(|m| m.get(&path).cloned());
                    let (status, ctype, body) = match (found, path.as_str()) {
                        (Some(h), _) => ("200 OK", "text/html", h),
                        (None, "/api") => ("200 OK", "application/json", "{\"spice\":42}".to_string()),
                        _ => ("404 Not Found", "text/plain", "nope".to_string()),
                    };
                    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    });
    let mut g = PAGES.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    let path = format!("/p{}", map.len());
    map.insert(path.clone(), html.to_string());
    format!("{base}{path}")
}

macro_rules! need_firefox { () => { match firefox() { Some(f) => f, None => { eprintln!("skipped: no Firefox found (set FIREFOX)"); return Ok(()); } } }; }

#[test]
fn firefox_click_fill_press_and_expect() -> Result<()> {
    let exe = need_firefox!();
    let b = Browser::launch_firefox(&exe)?;
    let p = b.new_page()?;
    p.goto(&page(r#"<title>sietch</title><p id=out>idle</p><input id=n>
        <form onsubmit="event.preventDefault(); out.textContent = 'hello ' + n.value"></form>
        <script>setTimeout(() => { const b = document.createElement('button'); b.textContent = 'Go';
          b.onclick = () => out.textContent = 'clicked'; document.body.append(b); }, 300);
          n.addEventListener('keydown', e => { if (e.key === 'Enter') out.textContent = 'entered ' + n.value; });</script>"#))?;
    assert_eq!(p.title()?, "sietch");
    p.locator("button").click()?;
    p.locator("#out").expect_text("clicked")?;
    p.locator("#n").fill("Paul")?;
    assert_eq!(p.locator("#n").input_value()?, "Paul");
    p.locator("#n").press("Enter")?;
    p.locator("#out").expect_text("entered Paul")?;
    Ok(())
}

#[test]
fn firefox_events_and_screenshots() -> Result<()> {
    let exe = need_firefox!();
    let b = Browser::launch_firefox(&exe)?;
    let p = b.new_page()?;
    p.goto(&page("<h1>Arrakis</h1><script>console.log('hello', 42); fetch('/api'); fetch('/missing'); setTimeout(() => { throw new Error('boom') }, 50)</script>"))?;
    p.wait_for_console("hello", |m| m.text.contains("hello"))?;
    assert_eq!(p.wait_for_response("/api")?.status, Some(200));
    assert_eq!(p.wait_for_response("/missing")?.status, Some(404));
    for _ in 0..40 { if !p.page_errors().is_empty() { break; } std::thread::sleep(Duration::from_millis(50)); }
    assert!(p.page_errors().iter().any(|e| e.contains("boom")), "{:?}", p.page_errors());
    let png = p.screenshot_bytes()?;
    assert_eq!(&png[1..4], b"PNG");
    Ok(())
}

#[test]
fn firefox_contexts_are_isolated() -> Result<()> {
    let exe = need_firefox!();
    let b = Browser::launch_firefox(&exe)?;
    let url = page("<title>t</title>");
    let (c1, c2) = (b.new_context()?, b.new_context()?);
    let (p1, p2) = (c1.new_page()?, c2.new_page()?);
    p1.goto(&url)?;
    p2.goto(&url)?;
    p1.evaluate("localStorage.setItem('ghost', 'in-c1')")?;
    assert_eq!(p1.evaluate("localStorage.getItem('ghost')")?, serde_json::json!("in-c1"));
    assert_eq!(p2.evaluate("localStorage.getItem('ghost')")?, serde_json::Value::Null);
    Ok(())
}

#[test]
fn firefox_selectors_hover_and_select() -> Result<()> {
    let exe = need_firefox!();
    let b = Browser::launch_firefox(&exe)?;
    let p = b.new_page()?;
    p.goto(&page(r##"<label for=e>Email address</label><input id=e>
        <div id=h style="width:80px;height:40px" onmouseover="document.title='hovered'">hover me</div>
        <select id=s onchange="o.textContent = this.value"><option value=a>Atreides</option><option value=h>Harkonnen</option></select><p id=o></p>
        <button onclick="document.title='pressed'">Open the Gate</button>"##))?;
    p.locator("label=email").fill("paul@arrakis.dev")?;
    assert_eq!(p.locator("#e").input_value()?, "paul@arrakis.dev");
    p.locator("#h").hover()?;
    assert_eq!(p.title()?, "hovered");
    p.locator("#s").select_option("Harkonnen")?;
    p.locator("#o").expect_text("h")?;
    p.locator(r#"role=button[name="open the gate"]"#).click()?;
    assert_eq!(p.title()?, "pressed");
    Ok(())
}
