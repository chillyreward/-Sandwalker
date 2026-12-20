# sandwalker

A tiny Playwright-style browser driver in Rust over the Chrome DevTools Protocol. Phase 0: launch headless Chrome, open a page, `goto`, `evaluate`, `title`, `text`, `click`, `screenshot`.

```
CHROME=/usr/bin/google-chrome cargo run -- "https://example.com" shot.png
```

## Roadmap (small steps)
1. Phase 0 (done): launch, goto, evaluate, screenshot.
2. Phase 1: locators (`page.locator("button").click()`), waits with timeouts, `fill`, `press`.
3. Phase 2: async with tokio, event stream (console, network), multiple pages and contexts.
4. Phase 3: test runner (`#[sandwalker::test]`), traces, parallel workers.
5. Phase 4: Firefox via WebDriver BiDi.
