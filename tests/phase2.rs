//! Phase 2: events, many pages and contexts, new selectors, and the async API.
use sandwalker::{Browser, Result};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

fn chrome() -> Option<String> {
    if let Ok(p) = std::env::var("CHROME") { return Some(p); }
    for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"] {
        if std::process::Command::new(name).arg("--version").output().is_ok() { return Some(name.to_string()); }
    }
    None
}

fn data_url(html: &str) -> String {
    let enc: String = html.chars().map(|c| match c { '%' => "%25".into(), '#' => "%23".into(), '\n' => " ".into(), c => c.to_string() }).collect();
    format!("data:text/html,{enc}")
}

/// A tiny HTTP server on localhost: `/` serves `page`, `/api` returns JSON, anything else is a 404.
/// It lives for the rest of the test process.
fn serve(page: &'static str) -> String {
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
                let (status, ctype, body) = match path.as_str() {
                    "/" => ("200 OK", "text/html", page.to_string()),
                    "/api" => ("200 OK", "application/json", "{\"spice\":42}".to_string()),
                    _ => ("404 Not Found", "text/plain", "nope".to_string()),
                };
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

macro_rules! need_chrome { () => { match chrome() { Some(c) => c, None => { eprintln!("skipped: no Chrome found (set CHROME)"); return Ok(()); } } }; }

#[test]
fn console_messages_and_page_errors_are_captured() -> Result<()> {
    let exe = need_chrome!();
    let b = Browser::launch(&exe)?;
    let p = b.new_page()?;
    p.goto(&data_url("<script>console.log('hello', 42); console.error('bad thing'); setTimeout(() => { throw new Error('boom') }, 50)</script>"))?;
    p.wait_for_console("bad thing", |m| m.kind == "error" && m.text == "bad thing")?;
    let msgs = p.console_messages();
    assert!(msgs.iter().any(|m| m.kind == "log" && m.text == "hello 42"), "{msgs:?}");
    for _ in 0..40 { if !p.page_errors().is_empty() { break; } std::thread::sleep(Duration::from_millis(50)); }
    assert!(p.page_errors().iter().any(|e| e.contains("boom")), "{:?}", p.page_errors());
    p.clear_logs();
    assert!(p.console_messages().is_empty());
    Ok(())
}

#[test]
fn network_requests_are_logged_with_status() -> Result<()> {
    let exe = need_chrome!();
    let base = serve("<script>fetch('/api'); fetch('/missing')</script>");
    let b = Browser::launch(&exe)?;
    let p = b.new_page()?;
    p.goto(&base)?;
    let api = p.wait_for_response("/api")?;
    assert_eq!(api.status, Some(200));
    assert_eq!(api.mime.as_deref(), Some("application/json"));
    let missing = p.wait_for_response("/missing")?;
    assert_eq!(missing.status, Some(404));
    assert!(p.network_log().iter().any(|e| e.url == format!("{base}/")), "page itself is logged");
    Ok(())
}

#[test]
fn several_pages_can_be_open_and_used_interleaved() -> Result<()> {
    let exe = need_chrome!();
    let b = Browser::launch(&exe)?;
    let a = b.new_page()?;
    let c = b.new_page()?;
    a.goto(&data_url("<button id=x onclick=\"document.title='a-clicked'\">go</button>"))?;
    c.goto(&data_url("<button id=x onclick=\"document.title='c-clicked'\">go</button>"))?;
    c.click("#x")?;
    a.click("#x")?;
    assert_eq!(a.title()?, "a-clicked");
    assert_eq!(c.title()?, "c-clicked");
    Ok(())
}

#[test]
fn contexts_do_not_share_storage() -> Result<()> {
    let exe = need_chrome!();
    let base = serve("<title>t</title>");
    let b = Browser::launch(&exe)?;
    let (c1, c2) = (b.new_context()?, b.new_context()?);
    let (p1, p2) = (c1.new_page()?, c2.new_page()?);
    p1.goto(&base)?;
    p2.goto(&base)?;
    p1.evaluate("localStorage.setItem('ghost', 'in-c1')")?;
    assert_eq!(p1.evaluate("localStorage.getItem('ghost')")?, serde_json::json!("in-c1"));
    assert_eq!(p2.evaluate("localStorage.getItem('ghost')")?, serde_json::Value::Null);
    // a second page in the same context does see it
    let p1b = c1.new_page()?;
    p1b.goto(&base)?;
    assert_eq!(p1b.evaluate("localStorage.getItem('ghost')")?, serde_json::json!("in-c1"));
    Ok(())
}

#[test]
fn one_browser_serves_pages_on_many_threads() -> Result<()> {
    let exe = need_chrome!();
    let b = Browser::launch(&exe)?;
    let hs: Vec<_> = (0..4).map(|i| {
        let b = b.clone();
        std::thread::spawn(move || -> Result<()> {
            let p = b.new_page()?;
            p.goto(&data_url(&format!("<input id=n><p id=o></p><script>n.oninput = () => o.textContent = 'got ' + n.value</script><title>t{i}</title>")))?;
            p.locator("#n").fill(&format!("v{i}"))?;
            p.locator("#o").expect_text(&format!("got v{i}"))?;
            assert_eq!(p.title()?, format!("t{i}"));
            Ok(())
        })
    }).collect();
    for h in hs { h.join().expect("thread panicked").map_err(|e| e.to_string())?; }
    Ok(())
}

#[test]
fn role_label_and_placeholder_selectors() -> Result<()> {
    let exe = need_chrome!();
    let b = Browser::launch(&exe)?;
    let p = b.new_page()?;
    p.goto(&data_url(r##"<label for=e>Email address</label><input id=e>
        <input placeholder="Search the sietch">
        <button onclick="document.title='pressed'">Open the Gate</button><a href="#top">Home</a><h2>Spice</h2>"##))?;
    p.locator("label=email").fill("paul@arrakis.dev")?;
    assert_eq!(p.locator("#e").input_value()?, "paul@arrakis.dev");
    p.locator("placeholder=sietch").fill("water")?;
    p.locator("role=heading").expect_text("Spice")?;
    p.locator(r#"role=button[name="open the gate"]"#).click()?;
    assert_eq!(p.title()?, "pressed");
    assert_eq!(p.locator("role=link").count()?, 1);
    Ok(())
}

#[test]
fn hover_and_select_option() -> Result<()> {
    let exe = need_chrome!();
    let b = Browser::launch(&exe)?;
    let p = b.new_page()?;
    p.goto(&data_url(r#"<div id=h style="width:80px;height:40px" onmouseover="document.title='hovered'">hover me</div>
        <select id=s onchange="document.getElementById('o').textContent = this.value"><option value=a>Atreides</option><option value=h>Harkonnen</option></select><p id=o></p>"#))?;
    p.locator("#h").hover()?;
    assert_eq!(p.title()?, "hovered");
    p.locator("#s").select_option("Harkonnen")?;
    p.locator("#o").expect_text("h")?;
    p.locator("#s").select_option("a")?;
    p.locator("#o").expect_text("a")?;
    let e = p.locator("#h").select_option("a").unwrap_err().to_string();
    assert!(e.contains("not a <select>"), "{e}");
    Ok(())
}

#[test]
fn steps_are_recorded_with_errors() -> Result<()> {
    let exe = need_chrome!();
    let b = Browser::launch(&exe)?;
    let mut p = b.new_page()?;
    p.set_default_timeout(Duration::from_millis(200));
    p.goto(&data_url("<button>ok</button>"))?;
    p.locator("button").click()?;
    let _ = p.locator("#nope").click();
    let steps = p.steps();
    assert_eq!(steps.iter().map(|s| s.action.as_str()).collect::<Vec<_>>(), ["goto", "click", "click"]);
    assert!(steps[1].error.is_none());
    assert!(steps[2].error.as_deref().unwrap().contains("no element matches"));
    Ok(())
}

#[tokio::test]
async fn async_api_drives_a_page() -> Result<()> {
    let Some(exe) = chrome() else { eprintln!("skipped: no Chrome found"); return Ok(()); };
    let b = sandwalker::asynch::Browser::launch(&exe).await?;
    let p = b.new_page().await?;
    p.goto(&data_url(r#"<p id=out>idle</p><script>setTimeout(() => { const b = document.createElement('button'); b.textContent = 'Go';
        b.onclick = () => out.textContent = 'clicked'; document.body.append(b); }, 300)</script>"#)).await?;
    p.locator("button").click().await?;
    p.locator("#out").expect_text("clicked").await?;
    p.locator("#out").expect_count(1).await?;
    assert_eq!(p.steps().len(), 4);
    Ok(())
}

#[tokio::test]
async fn async_pages_run_concurrently_with_join() -> Result<()> {
    let Some(exe) = chrome() else { eprintln!("skipped: no Chrome found"); return Ok(()); };
    let b = sandwalker::asynch::Browser::launch(&exe).await?;
    let work = |i: usize| {
        let b = b.clone();
        async move {
            let p = b.new_page().await?;
            p.goto(&data_url(&format!("<input id=n><p id=o></p><script>n.oninput = () => o.textContent = 'got ' + n.value</script><title>p{i}</title>"))).await?;
            p.locator("#n").fill(&format!("x{i}")).await?;
            p.locator("#o").expect_text(&format!("got x{i}")).await?;
            p.title().await
        }
    };
    let (a, c, d) = tokio::join!(work(0), work(1), work(2));
    assert_eq!((a?, c?, d?), ("p0".to_string(), "p1".to_string(), "p2".to_string()));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_futures_are_send_and_work_with_spawn() -> Result<()> {
    let Some(exe) = chrome() else { eprintln!("skipped: no Chrome found"); return Ok(()); };
    let b = sandwalker::asynch::Browser::launch(&exe).await?;
    let ctx = b.new_context().await?;
    let h = tokio::spawn(async move {
        let p = ctx.new_page().await?;
        p.goto(&data_url("<h1>Arrakis</h1>")).await?;
        p.locator("h1").inner_text().await
    });
    assert_eq!(h.await.map_err(|e| e.to_string())??, "Arrakis");
    Ok(())
}
