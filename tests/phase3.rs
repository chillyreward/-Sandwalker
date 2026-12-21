//! Phase 3: the `#[sandwalker::test]` runner: shared Chrome, isolated contexts, retries and failure traces.
use sandwalker::runner::{Options, try_run_async_with, try_run_with};
use sandwalker::{Page, Result};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn have_chrome() -> bool {
    std::env::var("CHROME").is_ok() || ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"].iter().any(|n| std::process::Command::new(n).arg("--version").output().is_ok())
}

fn data_url(html: &str) -> String {
    let enc: String = html.chars().map(|c| match c { '%' => "%25".into(), '#' => "%23".into(), '\n' => " ".into(), c => c.to_string() }).collect();
    format!("data:text/html,{enc}")
}

/// A localhost server whose page is the same for everyone: lets tests prove that contexts do not leak storage.
fn serve() -> String {
    static BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf);
                    let body = "<title>arena</title>";
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }).clone()
}

#[sandwalker::test]
fn macro_test_gets_a_ready_page(page: &Page) -> Result<()> {
    page.goto(&data_url("<h1>Arrakis</h1>"))?;
    page.locator("h1").expect_text("Arrakis")
}

#[sandwalker::test]
async fn async_macro_test_works_with_question_marks(page: Page) -> Result<()> {
    page.goto(&data_url("<p id=o>idle</p><button onclick=\"o.textContent='done'\">Go</button>")).await?;
    page.locator("button").click().await?;
    page.locator("#o").expect_text("done").await
}

// Four tests, run in parallel by the harness, each storing a different value under the same key.
// If contexts leaked, one of them would read another's value.
macro_rules! isolated {
    ($name:ident, $v:literal) => {
        #[sandwalker::test]
        fn $name(page: &Page) -> Result<()> {
            page.goto(&serve())?;
            assert_eq!(page.evaluate("localStorage.getItem('who')")?, serde_json::Value::Null);
            page.evaluate(&format!("localStorage.setItem('who', '{}')", $v))?;
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(page.evaluate("localStorage.getItem('who')")?, serde_json::json!($v));
            Ok(())
        }
    };
}
isolated!(isolated_a, "a");
isolated!(isolated_b, "b");
isolated!(isolated_c, "c");
isolated!(isolated_d, "d");

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("sandwalker-{tag}-{}", std::process::id()))
}

#[test]
fn a_failing_test_writes_a_trace() {
    if !have_chrome() { return; }
    let dir = temp_dir("trace");
    let opts = Options { trace_dir: dir.clone(), timeout: Duration::from_millis(300), ..Options::default() };
    let fail = try_run_with("traces::broken test", &opts, |p| {
        p.goto(&data_url("<h1>Spice</h1><script>console.log('visible in the trace')</script>"))?;
        p.locator("#missing").click()
    }).unwrap_err();
    assert!(fail.message.contains("no element matches #missing"), "{}", fail.message);
    let t = fail.trace.expect("a trace folder");
    assert!(t.ends_with("traces__broken_test"), "{t:?}");
    let html = std::fs::read_to_string(t.join("trace.html")).unwrap();
    for needle in ["no element matches #missing", "visible in the trace", "Spice", "data:image/png;base64,"] {
        assert!(html.contains(needle), "trace.html lacks {needle:?}");
    }
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(t.join("trace.json")).unwrap()).unwrap();
    assert_eq!(json["steps"].as_array().unwrap().len(), 2);
    assert_eq!(json["steps"][1]["action"], "click");
    assert!(json["console"].as_array().unwrap().iter().any(|m| m["text"] == "visible in the trace"));
    let png = std::fs::read(t.join("screenshot.png")).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    assert!(std::fs::read_to_string(t.join("page.html")).unwrap().contains("<h1>Spice</h1>"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_panicking_assertion_is_a_failure_with_its_message() {
    if !have_chrome() { return; }
    let opts = Options { trace_dir: temp_dir("panic"), ..Options::default() };
    let fail = try_run_with("traces::panics", &opts, |p| {
        p.goto(&data_url("<title>real title</title>"))?;
        assert_eq!(p.title()?, "wrong title", "title check");
        Ok(())
    }).unwrap_err();
    assert!(fail.message.contains("title check"), "{}", fail.message);
    assert!(fail.trace.is_some());
    let _ = std::fs::remove_dir_all(opts.trace_dir);
}

#[test]
fn retries_rerun_flaky_tests_in_a_fresh_context() {
    if !have_chrome() { return; }
    let dir = temp_dir("retry");
    let tries = AtomicUsize::new(0);
    let body = |p: &Page| -> Result<()> {
        p.goto(&data_url("<title>ok</title>"))?;
        // a fresh context each time: storage from the failed attempt is gone
        if tries.fetch_add(1, Ordering::SeqCst) == 0 { return Err("first attempt fails".into()); }
        Ok(())
    };
    let strict = Options { retries: 0, trace_dir: dir.clone(), ..Options::default() };
    let e = try_run_with("retry::strict", &strict, body).unwrap_err();
    assert_eq!(e.attempts, 1);
    tries.store(0, Ordering::SeqCst);
    let lenient = Options { retries: 2, ..strict };
    try_run_with("retry::lenient", &lenient, body).expect("passes on the second attempt");
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn async_failures_also_trace() {
    if !have_chrome() { return; }
    let dir = temp_dir("async");
    let opts = Options { trace_dir: dir.clone(), timeout: Duration::from_millis(300), ..Options::default() };
    let fail = try_run_async_with("traces::async broken", &opts, |p: sandwalker::asynch::Page| async move {
        p.goto(&data_url("<h1>Async</h1>")).await?;
        p.locator("#gone").expect_text("x").await
    }).unwrap_err();
    assert!(fail.message.contains("#gone"), "{}", fail.message);
    let t = fail.trace.unwrap();
    assert!(std::fs::read_to_string(t.join("trace.html")).unwrap().contains("expect_text"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn trace_always_keeps_a_trace_for_passing_tests() {
    if !have_chrome() { return; }
    let dir = temp_dir("always");
    let opts = Options { trace_dir: dir.clone(), trace_always: true, ..Options::default() };
    try_run_with("traces::passes", &opts, |p| p.goto(&data_url("<title>fine</title>"))).unwrap();
    assert!(std::fs::read_to_string(dir.join("traces__passes").join("trace.html")).unwrap().contains("passed"));
    let _ = std::fs::remove_dir_all(dir);
}
