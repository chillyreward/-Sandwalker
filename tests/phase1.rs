//! Integration tests. They need a Chrome/Chromium binary: set CHROME, or have `google-chrome` on PATH.
//! Without one they print a note and pass, so `cargo test` still works on machines with no browser.
use sandwalker::{Browser, Result};
use std::time::Duration;

fn chrome() -> Option<String> {
    if let Ok(p) = std::env::var("CHROME") { return Some(p); }
    for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"] {
        if std::process::Command::new(name).arg("--version").output().is_ok() { return Some(name.to_string()); }
    }
    None
}

fn page_url(html: &str) -> String {
    let enc: String = html.chars().map(|c| match c { '%' => "%25".into(), '#' => "%23".into(), '\n' => " ".into(), c => c.to_string() }).collect();
    format!("data:text/html,{enc}")
}

/// Run `f` against a fresh page showing `html`, or skip when there is no Chrome.
fn with_page(html: &str, f: impl FnOnce(&mut sandwalker::Page) -> Result<()>) -> Result<()> {
    let Some(exe) = chrome() else { eprintln!("skipped: no Chrome found (set CHROME)"); return Ok(()); };
    let mut b = Browser::launch(&exe)?;
    let mut p = b.new_page()?;
    p.goto(&page_url(html))?;
    f(&mut p)
}

#[test]
fn click_waits_for_a_late_button() -> Result<()> {
    with_page(r#"<p id=out>idle</p><script>
        setTimeout(() => { const b = document.createElement('button'); b.textContent = 'Go';
          b.onclick = () => document.getElementById('out').textContent = 'clicked'; document.body.append(b); }, 400);
      </script>"#, |p| {
        p.locator("button").click()?;
        p.locator("#out").expect_text("clicked")
    })
}

#[test]
fn text_selector_finds_by_visible_text() -> Result<()> {
    with_page(r#"<a href="javascript:void(0)" onclick="document.title='opened'">Open the Gate</a>"#, |p| {
        p.locator("text=open the gate").click()?;
        assert_eq!(p.title()?, "opened");
        Ok(())
    })
}

#[test]
fn fill_and_press_enter_submit_a_form() -> Result<()> {
    with_page(r#"<form onsubmit="event.preventDefault(); document.getElementById('r').textContent = 'hello ' + document.getElementById('n').value">
        <input id=n><button>Send</button></form><p id=r></p>"#, |p| {
        p.locator("#n").fill("Paul")?;
        assert_eq!(p.locator("#n").input_value()?, "Paul");
        p.locator("#n").press("Enter")?;
        p.locator("#r").expect_text("hello Paul")
    })
}

#[test]
fn press_types_characters() -> Result<()> {
    with_page(r#"<input id=n>"#, |p| {
        for k in ["s", "a", "n", "d"] { p.locator("#n").press(k)?; }
        assert_eq!(p.locator("#n").input_value()?, "sand");
        Ok(())
    })
}

#[test]
fn hidden_and_disabled_elements_time_out_with_a_reason() -> Result<()> {
    with_page(r#"<button id=h style="display:none">Hidden</button><button id=d disabled>Disabled</button>"#, |p| {
        p.set_default_timeout(Duration::from_millis(300));
        let e = p.locator("#h").click().unwrap_err().to_string();
        assert!(e.contains("not visible"), "{e}");
        let e = p.locator("#d").click().unwrap_err().to_string();
        assert!(e.contains("disabled"), "{e}");
        let e = p.locator("#missing").click().unwrap_err().to_string();
        assert!(e.contains("no element matches"), "{e}");
        Ok(())
    })
}

#[test]
fn covered_elements_are_not_clicked() -> Result<()> {
    with_page(r#"<button id=b onclick="document.title='hit'">Under</button>
        <div style="position:fixed;inset:0;background:#fff8"></div>"#, |p| {
        p.set_default_timeout(Duration::from_millis(300));
        let e = p.locator("#b").click().unwrap_err().to_string();
        assert!(e.contains("covers"), "{e}");
        assert_eq!(p.title()?, "");
        Ok(())
    })
}

#[test]
fn count_nth_and_visibility() -> Result<()> {
    with_page(r#"<ul><li>one</li><li>two</li><li style="display:none">three</li></ul>"#, |p| {
        assert_eq!(p.locator("li").count()?, 3);
        assert_eq!(p.locator("li").nth(1).inner_text()?, "two");
        assert!(!p.locator("li").last().is_visible()?);
        assert!(p.locator("li").first().is_visible()?);
        p.locator("li").expect_count(3)?;
        assert!(p.locator("nope").expect_count(1).is_err());
        Ok(())
    })
}

#[test]
fn expect_text_retries_until_it_matches() -> Result<()> {
    with_page(r#"<p id=s>loading</p><script>setTimeout(() => s.textContent = 'ready: spice', 500)</script>"#, |p| {
        p.locator("#s").expect_text("ready")?;
        p.set_default_timeout(Duration::from_millis(200));
        let e = p.locator("#s").expect_text("never").unwrap_err().to_string();
        assert!(e.contains("text was"), "{e}");
        Ok(())
    })
}

#[test]
fn launches_can_run_in_parallel() {
    let hs: Vec<_> = (0..3).map(|i| std::thread::spawn(move || {
        with_page(&format!("<title>p{i}</title><h1>{i}</h1>"), |p| { assert_eq!(p.title()?, format!("p{i}")); Ok(()) })
            .map_err(|e| e.to_string())
    })).collect();
    for h in hs { h.join().expect("thread panicked").expect("launch failed"); }
}
