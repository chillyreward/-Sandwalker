# sandwalker

A small Playwright-style browser driver in Rust, speaking the Chrome DevTools Protocol directly. It launches headless Chrome, drives a page with auto-waiting locators, and has no runtime beyond `tungstenite` and `serde_json`.

It is a learning project, not a Playwright replacement. What works today is listed below, and so is what doesn't.

## Quick start

```rust
use sandwalker::{Browser, Result};

fn main() -> Result<()> {
    let mut browser = Browser::launch("google-chrome")?;   // or the path to Chromium
    let mut page = browser.new_page()?;
    page.goto("https://example.com")?;

    page.locator("text=more information").click()?;        // waits until it is visible, enabled and uncovered
    page.locator("h1").expect_text("Example")?;            // retries until it matches or times out
    page.screenshot("out.png")?;
    Ok(())
}
```

Run the demo binary: `CHROME=/usr/bin/google-chrome cargo run -- "https://example.com" shot.png`

## What works (phases 0 to 2, Chrome)

| Area | API |
|---|---|
| Browser | `Browser::launch(exe)`, `new_page()`, `new_context()` (isolated cookies and storage). `Browser` is cheap to clone and shared across threads; Chrome exits when the last clone, page and context are dropped. Launches get their own profile and OS-chosen port. |
| Navigation | `page.goto(url)`, `page.title()`, `page.evaluate(js)`, `page.screenshot(path)` |
| Selectors | CSS (`"#id .class"`, or `css=...`), `text=...` (case-insensitive, own text), `role=button[name="Go"]`, `label=Email`, `placeholder=Search` |
| Locators | `page.locator(sel)` with `.nth(i)`, `.first()`, `.last()` |
| Actions | `click()` (real mouse event at the element centre), `hover()`, `fill(value)`, `select_option(value or label)`, `press(key)` (`Enter`, `Tab`, `Escape`, arrows, characters) |
| Reads | `inner_text()`, `input_value()`, `get_attribute(name)`, `count()`, `is_visible()` |
| Waiting | Actions wait until the element exists, is visible, is enabled and is not covered by another element, polling every 50 ms. Default timeout 5 s, change with `page.set_default_timeout(d)`. Timeouts say why: "element is not visible", "another element covers the click point". |
| Events | `page.console_messages()`, `page_errors()` (uncaught exceptions), `network_log()` (url, method, status, mime, failure), `wait_for_console(..)`, `wait_for_response(url_part)`, `clear_logs()` |
| Steps | every `goto` and locator action is recorded with timing and error: `page.steps()` |
| Async | `sandwalker::asynch::{Browser, Context, Page, Locator}`: the same API with `.await`, on tokio. Futures are `Send`, so `tokio::spawn` and `tokio::join!` work. |
| Expectations | `expect_text(s)`, `expect_count(n)`, `wait_for()` retry until they pass or time out |

## Test runner (phase 3)

```rust
#[sandwalker::test]
fn adds_to_cart(page: &sandwalker::Page) -> sandwalker::Result<()> {
    page.goto("http://localhost:3000")?;
    page.click("text=Add to cart")?;
    page.locator("#cart-count").expect_text("1")?;
    Ok(())
}

#[sandwalker::test]
async fn works_async_too(page: sandwalker::asynch::Page) -> sandwalker::Result<()> {
    page.goto("http://localhost:3000").await?;
    Ok(())
}
```

- One browser per test process, a fresh isolated context and page for every test and every retry. Tests run in parallel under `cargo test`.
- A failed or panicking test writes `target/sandwalker-traces/<test name>/` with `trace.html` (open it in a browser: screenshot, every step with timing, console, network, DOM), `trace.json`, `screenshot.png` and `page.html`.
- No browser found: the test prints a note and passes, unless `SANDWALKER_REQUIRE_BROWSER=1`.

| Env var | Meaning |
|---|---|
| `CHROME` | Path to Chrome, Chromium or Edge (default: `google-chrome`, `chromium`... on PATH) |
| `SANDWALKER_BROWSER=firefox` | Run the suite on Firefox. Binary from `FIREFOX`, or `firefox` on PATH |
| `SANDWALKER_RETRIES` | Re-run a failing test this many times (default 0) |
| `SANDWALKER_TIMEOUT_MS` | Default action timeout |
| `SANDWALKER_TRACE_DIR` | Where traces go |
| `SANDWALKER_TRACE=always` | Write a trace for passing tests too |
| `SANDWALKER_REQUIRE_BROWSER=1` | Fail instead of skip when no browser is found |

## Firefox (phase 4)

```rust
let browser = sandwalker::Browser::launch_firefox("firefox")?;   // headless, throwaway profile
let page = browser.new_page()?;                                   // same Page and Locator API as Chrome
```

Firefox is driven over WebDriver BiDi. Page and locator code is unchanged: each Chrome-shaped command is translated to its BiDi equivalent in `src/bidi.rs`, and BiDi events (console, uncaught errors, network) feed the same logs. Also available: `Browser::launch_engine(Engine::Firefox, exe)`, `Browser::connect_firefox(ws_url)` for a browser that is already running, and the async `asynch::Browser::launch_firefox`.

**How well is this verified?** The translation layer is covered by unit tests and by a mock BiDi server (`tests/phase4.rs`), which checks the exact commands sent and how replies and events are read. It was written on a machine with no Firefox, so the live tests in `tests/phase4_firefox.rs` (click, fill, press, hover, select, events, screenshots, context isolation) have never run against a real Firefox by the author. CI runs them in a separate `firefox` job on ubuntu-latest; that job is allowed to fail without blocking the Chrome checks. Treat Firefox support as experimental until that job is green. Not supported on Firefox yet: anything not in the translated command list (for example `Input.insertText`); unsupported commands return a clear error.

## Not done yet

- File upload, frames, shadow DOM, downloads, dialogs.
- WebKit.
- Proper BiDi event for page load without navigation, and native BiDi `script.callFunction` (everything goes through `script.evaluate` for now).

## Tests

```
CHROME=/usr/bin/google-chrome cargo test --workspace
FIREFOX=firefox cargo test --test phase4 --test phase4_firefox      # needs Firefox
```

Chrome integration tests run real Chrome against local pages: late-appearing buttons, hidden and covered elements, forms, retrying expectations, parallel launches, events, async, the runner and its traces. GitHub Actions runs build, clippy and the Chrome tests on every push, plus the Firefox job described above (`.github/workflows/ci.yml`).

## Roadmap

1. Phase 0 (done): launch, goto, evaluate, screenshot.
2. Phase 1 (done): locators, auto-waits, fill, press, tests, CI.
3. Phase 2 (done): shared connection, console and network events, multiple pages and contexts, async API.
4. Phase 3 (done): `#[sandwalker::test]`, shared browser, isolated contexts, retries, failure traces.
5. Phase 4 (done, Firefox live checks pending in CI): Firefox via WebDriver BiDi.
6. Next: file upload and dialogs, frames, request interception, a trace viewer with a timeline of screenshots.
