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

## What works (phases 0 to 2)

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

## Not done yet

- File upload, frames, shadow DOM, downloads, dialogs.
- A test-runner macro, traces, parallel workers.
- Firefox (WebDriver BiDi).

## Tests

```
CHROME=/usr/bin/google-chrome cargo test
```

The integration tests in `tests/phase1.rs` run real Chrome against `data:` pages (late-appearing buttons, hidden and covered elements, forms, retrying expectations, parallel launches). Without a Chrome binary they print a note and pass. GitHub Actions runs build, clippy and the tests on every push (`.github/workflows/ci.yml`).

## Roadmap

1. Phase 0 (done): launch, goto, evaluate, screenshot.
2. Phase 1 (done): locators, auto-waits, fill, press, tests, CI.
3. Phase 2 (done): shared connection, console and network events, multiple pages and contexts, async API.
4. Phase 3: test runner (`#[sandwalker::test]`), traces, parallel workers.
5. Phase 4: Firefox via WebDriver BiDi.
