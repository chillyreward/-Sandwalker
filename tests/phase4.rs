//! Phase 4: the Firefox backend (WebDriver BiDi), checked against a mock BiDi server.
//!
//! The mock records every command it receives and answers with canned, spec-shaped replies and events.
//! That proves the translation layer sends the right BiDi and understands the answers. It does not prove
//! real Firefox agrees: the live checks are in tests/phase4_firefox.rs (run in CI, where Firefox exists).
use sandwalker::{Browser, Result};
use serde_json::{Value, json};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tungstenite::Message;

type Log = Arc<Mutex<Vec<(String, Value)>>>;

struct Mock {
    url: String,
    log: Log,
}

impl Mock {
    fn methods(&self) -> Vec<String> { self.log.lock().unwrap().iter().map(|(m, _)| m.clone()).collect() }
    fn find(&self, method: &str) -> Vec<Value> { self.log.lock().unwrap().iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect() }
    fn wait_for(&self, method: &str) {
        for _ in 0..100 { if !self.find(method).is_empty() { return; } std::thread::sleep(Duration::from_millis(20)); }
        panic!("mock never received {method}; got {:?}", self.methods());
    }
}

fn mock() -> Mock {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://127.0.0.1:{}/session", l.local_addr().unwrap().port());
    let log: Log = Arc::default();
    let log2 = log.clone();
    std::thread::spawn(move || {
        let (stream, _) = l.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut contexts = 0;
        while let Ok(Message::Text(t)) = ws.read() {
            let v: Value = serde_json::from_str(&t).unwrap();
            let (id, method, params) = (v["id"].clone(), v["method"].as_str().unwrap().to_string(), v["params"].clone());
            log2.lock().unwrap().push((method.clone(), params.clone()));
            let expr = params["expression"].as_str().unwrap_or("");
            let mut events: Vec<Value> = vec![];
            let reply = match method.as_str() {
                "session.new" => Ok(json!({"sessionId":"s1","capabilities":{}})),
                "browser.createUserContext" => Ok(json!({"userContext":"uc-1"})),
                "browsingContext.create" => {
                    contexts += 1;
                    let ctx = format!("ctx-{contexts}");
                    events.push(json!({"type":"event","method":"log.entryAdded","params":{"type":"console","method":"warn","level":"warning","text":"careful","source":{"context":ctx}}}));
                    events.push(json!({"type":"event","method":"log.entryAdded","params":{"type":"javascript","level":"error","text":"Error: boom","source":{"context":ctx}}}));
                    events.push(json!({"type":"event","method":"network.beforeRequestSent","params":{"context":ctx,"request":{"request":"r1","url":"http://example.test/api","method":"GET"}}}));
                    events.push(json!({"type":"event","method":"network.responseCompleted","params":{"context":ctx,"request":{"request":"r1"},"response":{"status":200,"mimeType":"text/html"}}}));
                    Ok(json!({"context":ctx}))
                }
                "script.evaluate" if expr.contains("throw") => Ok(json!({"type":"exception","exceptionDetails":{"text":"Error: x"},"realm":"r"})),
                "script.evaluate" => {
                    let result = if expr == "document.readyState" { json!({"type":"string","value":"complete"}) }
                        else if expr == "document.title" { json!({"type":"string","value":"Mock Title"}) }
                        else if expr.contains("\"click-target\"") { json!({"type":"object","value":[["ok",{"type":"boolean","value":true}],["x",{"type":"number","value":40.4}],["y",{"type":"number","value":20.6}]]}) }
                        else if expr.contains("\"text\"") { json!({"type":"object","value":[["ok",{"type":"boolean","value":true}],["value",{"type":"string","value":"hello"}]]}) }
                        else if expr.contains("\"focus\"") || expr.contains("\"fill\"") { json!({"type":"object","value":[["ok",{"type":"boolean","value":true}]]}) }
                        else { json!({"type":"undefined"}) };
                    Ok(json!({"type":"success","result":result,"realm":"r"}))
                }
                "browsingContext.navigate" if params["url"].as_str().unwrap_or("").contains("fail") => Err(("unknown error", "NS_ERROR_UNKNOWN_HOST")),
                "browsingContext.navigate" => Ok(json!({"navigation":"n1","url":params["url"]})),
                "browsingContext.captureScreenshot" => Ok(json!({"data":"aGVsbG8="})),
                _ => Ok(json!({})),
            };
            let msg = match reply {
                Ok(r) => json!({"type":"success","id":id,"result":r}),
                Err((e, m)) => json!({"type":"error","id":id,"error":e,"message":m}),
            };
            ws.send(Message::Text(msg.to_string())).unwrap();
            for e in events { ws.send(Message::Text(e.to_string())).unwrap(); }
        }
    });
    Mock { url, log }
}

#[test]
fn a_page_round_trip_speaks_bidi() -> Result<()> {
    let m = mock();
    let b = Browser::connect_firefox(&m.url)?;
    let ctx = b.new_context()?;
    let p = ctx.new_page()?;
    // setup commands
    let subs = &m.find("session.subscribe")[0]["events"];
    assert!(subs.as_array().unwrap().contains(&json!("network.responseCompleted")));
    assert_eq!(m.find("browsingContext.create")[0], json!({"type":"tab","userContext":"uc-1"}));

    p.goto("http://example.test/")?;
    assert_eq!(m.find("browsingContext.navigate")[0], json!({"context":"ctx-1","url":"http://example.test/","wait":"complete"}));
    assert_eq!(p.title()?, "Mock Title");
    let eval = &m.find("script.evaluate")[0];
    assert_eq!(eval["target"], json!({"context":"ctx-1"}));
    assert_eq!(eval["awaitPromise"], json!(false));

    // click: pointer move (rounded), down, up
    p.locator("button").click()?;
    let acts = m.find("input.performActions");
    let seq = |a: &Value| a["actions"][0]["actions"].clone();
    assert_eq!(seq(&acts[0]), json!([{"type":"pointerMove","x":40,"y":21,"origin":"viewport"}]));
    assert_eq!(seq(&acts[1]), json!([{"type":"pointerMove","x":40,"y":21,"origin":"viewport"},{"type":"pointerDown","button":0}]));
    assert_eq!(seq(&acts[2]), json!([{"type":"pointerMove","x":40,"y":21,"origin":"viewport"},{"type":"pointerUp","button":0}]));
    assert_eq!(acts[1]["actions"][0]["parameters"], json!({"pointerType":"mouse"}));

    // keys use WebDriver code points
    p.locator("input").press("Enter")?;
    let acts = m.find("input.performActions");
    let keys: Vec<Value> = acts.iter().filter(|a| a["actions"][0]["type"] == "key").map(|a| a["actions"][0]["actions"][0].clone()).collect();
    assert_eq!(keys, vec![json!({"type":"keyDown","value":"\u{E007}"}), json!({"type":"keyUp","value":"\u{E007}"})]);

    // reads decode RemoteValues
    assert_eq!(p.locator("p").inner_text()?, "hello");
    assert_eq!(p.screenshot_bytes()?, b"hello");

    // events land in the page logs
    assert!(p.console_messages().iter().any(|c| c.kind == "warning" && c.text == "careful"));
    assert!(p.page_errors().contains(&"Error: boom".to_string()));
    let net = p.wait_for_response("/api")?;
    assert_eq!((net.status, net.mime.as_deref()), (Some(200), Some("text/html")));

    // errors keep their CDP-style shapes
    let e = p.goto("http://fail.invalid/").unwrap_err().to_string();
    assert!(e.contains("navigation to") && e.contains("NS_ERROR_UNKNOWN_HOST"), "{e}");
    let e = p.evaluate("throw new Error('x')").unwrap_err().to_string();
    assert!(e.contains("JS error") && e.contains("Error: x"), "{e}");

    // steps are recorded the same way as on Chrome
    assert!(p.steps().iter().any(|s| s.action == "click" && s.error.is_none()));

    // cleanup commands
    drop(p);
    m.wait_for("browsingContext.close");
    assert_eq!(m.find("browsingContext.close")[0], json!({"context":"ctx-1"}));
    drop(ctx);
    m.wait_for("browser.removeUserContext");
    assert_eq!(m.find("browser.removeUserContext")[0], json!({"userContext":"uc-1"}));
    Ok(())
}

#[tokio::test]
async fn the_async_api_works_on_bidi_too() -> Result<()> {
    let m = mock();
    let b = sandwalker::asynch::Browser::connect_firefox(&m.url).await?;
    let p = b.new_page().await?;
    p.goto("http://example.test/").await?;
    assert_eq!(p.title().await?, "Mock Title");
    p.locator("button").click().await?;
    assert_eq!(p.locator("p").inner_text().await?, "hello");
    assert_eq!(m.find("input.performActions").len(), 3);
    Ok(())
}

#[test]
fn a_missing_firefox_binary_is_an_error_not_a_hang() {
    let started = std::time::Instant::now();
    assert!(Browser::launch_firefox("/definitely/not/firefox").is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
}
