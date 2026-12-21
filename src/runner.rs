//! The test runner behind `#[sandwalker::test]`.
//!
//! * One browser per test process, shared by every test (started on first use, killed at exit).
//! * Each test gets its own isolated context and page, so tests can run in parallel (`cargo test` already
//!   does that with threads; `-- --test-threads=N` sets the number of workers).
//! * On failure (an `Err` or a panic) a trace folder is written: `trace.html`, `trace.json`, `screenshot.png`, `page.html`.
//! * Optional retries for flaky tests, a default timeout, and a switch to keep traces for passing tests too.
//!
//! Environment: `CHROME` (binary), `SANDWALKER_RETRIES`, `SANDWALKER_TIMEOUT_MS`, `SANDWALKER_TRACE_DIR`,
//! `SANDWALKER_TRACE=always`, `SANDWALKER_REQUIRE_BROWSER=1` (fail instead of skipping when there is no browser),
//! `SANDWALKER_BROWSER=firefox` (run the whole suite on Firefox; binary from `FIREFOX` or `firefox` on PATH).
use crate::{Browser, Engine, Page, Result, asynch, trace};
use std::any::Any;
use std::fmt;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Options {
    /// Extra attempts after a failure (each in a fresh context).
    pub retries: u32,
    /// Default timeout for auto-waiting actions.
    pub timeout: Duration,
    /// Where traces go (one folder per test).
    pub trace_dir: PathBuf,
    /// Also write a trace when the test passes.
    pub trace_always: bool,
    /// Fail the test when no Chrome can be found, instead of skipping it.
    pub require_browser: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { retries: 0, timeout: Duration::from_secs(5), trace_dir: PathBuf::from("target/sandwalker-traces"), trace_always: false, require_browser: false }
    }
}

impl Options {
    pub fn from_env() -> Options {
        let mut o = Options::default();
        if let Some(n) = std::env::var("SANDWALKER_RETRIES").ok().and_then(|v| v.parse().ok()) { o.retries = n; }
        if let Some(ms) = std::env::var("SANDWALKER_TIMEOUT_MS").ok().and_then(|v| v.parse().ok()) { o.timeout = Duration::from_millis(ms); }
        if let Ok(d) = std::env::var("SANDWALKER_TRACE_DIR") { o.trace_dir = PathBuf::from(d); }
        o.trace_always = std::env::var("SANDWALKER_TRACE").map(|v| v == "always").unwrap_or(false);
        o.require_browser = std::env::var("SANDWALKER_REQUIRE_BROWSER").map(|v| v == "1").unwrap_or(false);
        o
    }
}

/// Why a test failed, and where to look.
#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub attempts: u32,
    pub trace: Option<PathBuf>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)?;
        if self.attempts > 1 { write!(f, "\n(failed {} attempts)", self.attempts)?; }
        if let Some(t) = &self.trace { write!(f, "\ntrace: {}", t.join("trace.html").display())?; }
        Ok(())
    }
}

/// Helper used by the macro so `?` works inside async test bodies.
pub fn typed<F: Future<Output = Result<()>>>(f: F) -> F { f }

/// Run a blocking test body. Panics (failing the test) if it fails.
pub fn run(name: &str, f: impl Fn(&Page) -> Result<()>) { run_with(name, &Options::from_env(), f) }

pub fn run_with(name: &str, opts: &Options, f: impl Fn(&Page) -> Result<()>) {
    if let Err(fail) = try_run_with(name, opts, f) { panic!("{fail}"); }
}

/// Like [`run_with`], but returns the failure instead of panicking.
pub fn try_run_with(name: &str, opts: &Options, f: impl Fn(&Page) -> Result<()>) -> std::result::Result<(), Failure> {
    drive(name, opts, &|page: Arc<Page>| catch_unwind(AssertUnwindSafe(|| f(&page))))
}

/// Run an async test body on a small tokio runtime. Panics if it fails.
pub fn run_async<F, Fut>(name: &str, f: F) where F: Fn(asynch::Page) -> Fut, Fut: Future<Output = Result<()>> {
    run_async_with(name, &Options::from_env(), f)
}

pub fn run_async_with<F, Fut>(name: &str, opts: &Options, f: F) where F: Fn(asynch::Page) -> Fut, Fut: Future<Output = Result<()>> {
    if let Err(fail) = try_run_async_with(name, opts, f) { panic!("{fail}"); }
}

pub fn try_run_async_with<F, Fut>(name: &str, opts: &Options, f: F) -> std::result::Result<(), Failure>
where F: Fn(asynch::Page) -> Fut, Fut: Future<Output = Result<()>> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().expect("tokio runtime");
    drive(name, opts, &|page: Arc<Page>| catch_unwind(AssertUnwindSafe(|| rt.block_on(f(asynch::Page::from_sync(page))))))
}

fn drive(name: &str, opts: &Options, body: &dyn Fn(Arc<Page>) -> std::thread::Result<Result<()>>) -> std::result::Result<(), Failure> {
    let fail = |m: String| Failure { message: m, attempts: 0, trace: None };
    let Some((engine, exe)) = find_browser() else {
        if opts.require_browser { return Err(fail("no browser found (set CHROME, or SANDWALKER_BROWSER=firefox and FIREFOX)".into())); }
        eprintln!("skipped {name}: no browser found (set CHROME, or SANDWALKER_BROWSER=firefox and FIREFOX)");
        return Ok(());
    };
    let browser = shared(engine, &exe).map_err(|e| fail(format!("could not start the browser: {e}")))?;
    let (mut last, mut trace) = (String::new(), None);
    for attempt in 0..=opts.retries {
        let ctx = browser.new_context().map_err(|e| fail(format!("could not create a context: {e}")))?;
        let page = Arc::new(ctx.new_page().map_err(|e| fail(format!("could not open a page: {e}")))?);
        page.set_default_timeout(opts.timeout);
        let failure = match body(page.clone()) {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(p) => Some(panic_text(&*p)),
        };
        match failure {
            None => {
                if opts.trace_always { let _ = trace::write(&opts.trace_dir, name, "passed", &page); }
                if attempt > 0 { eprintln!("sandwalker: {name} passed on retry {attempt} (flaky)"); }
                return Ok(());
            }
            Some(msg) => {
                trace = trace::write(&opts.trace_dir, name, &msg, &page).ok();
                last = msg;
            }
        }
    }
    Err(Failure { message: last, attempts: opts.retries + 1, trace })
}

fn panic_text(p: &(dyn Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() { s.to_string() }
    else if let Some(s) = p.downcast_ref::<String>() { s.clone() }
    else { "test panicked".into() }
}

/// Pick the engine and binary: `SANDWALKER_BROWSER=firefox` selects Firefox (`FIREFOX` or `firefox` on PATH),
/// anything else Chrome (`CHROME`, or the first of google-chrome, chromium, ... on PATH).
fn find_browser() -> Option<(Engine, String)> {
    let on_path = |names: &[&str]| names.iter().find(|n| std::process::Command::new(n).arg("--version").output().is_ok()).map(|n| n.to_string());
    if std::env::var("SANDWALKER_BROWSER").map(|v| v.eq_ignore_ascii_case("firefox")).unwrap_or(false) {
        let exe = std::env::var("FIREFOX").ok().or_else(|| on_path(&["firefox"]))?;
        return Some((Engine::Firefox, exe));
    }
    let exe = std::env::var("CHROME").ok().or_else(|| on_path(&["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"]))?;
    Some((Engine::Chrome, exe))
}

static SHARED: Mutex<Option<Browser>> = Mutex::new(None);

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

extern "C" fn shutdown_shared_browser() {
    if let Ok(mut g) = SHARED.lock() { g.take(); }
}

/// The one browser every test in this process shares. Started on first use, killed when the process exits.
fn shared(engine: Engine, exe: &str) -> Result<Browser> {
    let mut g = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(b) = g.as_ref()
        && !b.inner.conn.is_closed()
    {
        return Ok(b.clone());
    }
    let first = g.is_none();
    let b = Browser::launch_engine(engine, exe)?;
    if first {
        // SAFETY: `atexit` is the C library's registration function; the callback is a plain extern "C" fn.
        unsafe { atexit(shutdown_shared_browser); }
    }
    *g = Some(b.clone());
    Ok(b)
}
