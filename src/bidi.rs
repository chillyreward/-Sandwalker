//! WebDriver BiDi (Firefox) support, as a translation layer under the same page and locator code.
//!
//! Pages and locators speak a handful of CDP-shaped commands (`Runtime.evaluate`, `Page.navigate`,
//! `Input.dispatchMouseEvent`, ...). On a BiDi connection each one is rewritten into the matching BiDi
//! command here, and the reply is reshaped back, so nothing above this module knows which browser it is
//! talking to. Events (console, uncaught errors, network) are mapped into the same page logs.
//!
//! Status: unit-tested here and against a mock BiDi server (tests/phase4.rs). The live Firefox tests in
//! tests/phase4_firefox.rs run in CI, where Firefox is installed.
use crate::conn::{ConsoleMessage, LogEvent, NetworkEntry};
use serde_json::{Map as JsonMap, Value, json};

type Res = std::result::Result<Value, String>;
pub(crate) type MapFn = Box<dyn FnOnce(Res) -> Res + Send>;

pub(crate) enum Translated {
    /// Answered locally, nothing to send.
    Now(Res),
    /// Send this BiDi command, then pass its result through `map`.
    Send { method: String, params: Value, map: MapFn },
}

fn send(method: &str, params: Value, map: impl FnOnce(Res) -> Res + Send + 'static) -> Translated {
    Translated::Send { method: method.into(), params, map: Box::new(map) }
}

fn same(r: Res) -> Res { r }

pub(crate) fn translate(method: &str, p: &Value, session: Option<&str>) -> Translated {
    let ctx = session.unwrap_or("");
    match method {
        // Subscriptions were made once, for every context, when the session opened.
        "Page.enable" | "Runtime.enable" | "Network.enable" => Translated::Now(Ok(json!({}))),
        "Target.createBrowserContext" => send("browser.createUserContext", json!({}), |r| r.map(|v| json!({ "browserContextId": v["userContext"] }))),
        "Target.disposeBrowserContext" => send("browser.removeUserContext", json!({ "userContext": p["browserContextId"] }), same),
        "Target.createTarget" => {
            let mut params = json!({ "type": "tab" });
            if let Some(c) = p.get("browserContextId") { params["userContext"] = c.clone(); }
            send("browsingContext.create", params, |r| r.map(|v| json!({ "targetId": v["context"] })))
        }
        // A BiDi browsing context id doubles as the "session" that scopes later commands.
        "Target.attachToTarget" => Translated::Now(Ok(json!({ "sessionId": p["targetId"] }))),
        "Target.closeTarget" => send("browsingContext.close", json!({ "context": p["targetId"] }), same),
        "Runtime.evaluate" => send(
            "script.evaluate",
            json!({
                "expression": p["expression"],
                "target": { "context": ctx },
                "awaitPromise": false,
                "resultOwnership": "none",
                "serializationOptions": { "maxObjectDepth": 20, "maxDomDepth": 0 },
            }),
            |r| {
                let v = r?;
                if v["type"] == "exception" {
                    let text = v["exceptionDetails"]["text"].as_str().unwrap_or("exception").to_string();
                    Ok(json!({ "exceptionDetails": { "text": text, "exception": { "description": text } } }))
                } else {
                    Ok(json!({ "result": { "value": decode_remote(&v["result"]) } }))
                }
            },
        ),
        "Page.navigate" => send(
            "browsingContext.navigate",
            json!({ "context": ctx, "url": p["url"], "wait": "complete" }),
            // CDP reports network failures as `errorText` on a successful reply; keep that shape.
            |r| match r { Ok(v) => Ok(json!({ "loaderId": v["navigation"] })), Err(e) => Ok(json!({ "errorText": e })) },
        ),
        "Page.reload" => send("browsingContext.reload", json!({ "context": ctx, "wait": "complete" }), same),
        "Page.captureScreenshot" => send("browsingContext.captureScreenshot", json!({ "context": ctx }), same),
        "Input.dispatchMouseEvent" => {
            let (x, y) = (p["x"].as_f64().unwrap_or(0.0).round() as i64, p["y"].as_f64().unwrap_or(0.0).round() as i64);
            let mut actions = vec![json!({ "type": "pointerMove", "x": x, "y": y, "origin": "viewport" })];
            match p["type"].as_str() {
                Some("mousePressed") => actions.push(json!({ "type": "pointerDown", "button": 0 })),
                Some("mouseReleased") => actions.push(json!({ "type": "pointerUp", "button": 0 })),
                _ => {}
            }
            send(
                "input.performActions",
                json!({ "context": ctx, "actions": [{ "type": "pointer", "id": "mouse", "parameters": { "pointerType": "mouse" }, "actions": actions }] }),
                same,
            )
        }
        "Input.dispatchKeyEvent" => {
            let kind = if p["type"] == "keyUp" { "keyUp" } else { "keyDown" };
            let value = key_value(p["key"].as_str().unwrap_or(""));
            send(
                "input.performActions",
                json!({ "context": ctx, "actions": [{ "type": "key", "id": "keyboard", "actions": [{ "type": kind, "value": value }] }] }),
                same,
            )
        }
        other => Translated::Now(Err(format!("{other} is not supported on the Firefox backend"))),
    }
}

/// WebDriver's private-use code points for named keys; other keys are sent as themselves.
pub(crate) fn key_value(key: &str) -> String {
    match key {
        "Enter" => "\u{E007}", "Tab" => "\u{E004}", "Backspace" => "\u{E003}", "Delete" => "\u{E017}", "Escape" => "\u{E00C}",
        "ArrowLeft" => "\u{E012}", "ArrowUp" => "\u{E013}", "ArrowRight" => "\u{E014}", "ArrowDown" => "\u{E015}",
        other => other,
    }.to_string()
}

/// Turn a BiDi `script.RemoteValue` into plain JSON, the way `returnByValue` does in CDP.
pub(crate) fn decode_remote(v: &Value) -> Value {
    match v["type"].as_str() {
        Some("string") | Some("boolean") | Some("bigint") | Some("date") => v["value"].clone(),
        // NaN and Infinity arrive as strings; JSON has no way to hold them.
        Some("number") => if v["value"].is_number() { v["value"].clone() } else { Value::Null },
        Some("array") | Some("set") => Value::Array(v["value"].as_array().map(|a| a.iter().map(decode_remote).collect()).unwrap_or_default()),
        Some("object") | Some("map") => {
            let mut out = JsonMap::new();
            for pair in v["value"].as_array().into_iter().flatten() {
                let key = match &pair[0] {
                    Value::String(s) => s.clone(),
                    other => decode_remote(other).as_str().unwrap_or("").to_string(),
                };
                out.insert(key, decode_remote(&pair[1]));
            }
            Value::Object(out)
        }
        _ => Value::Null, // undefined, null, nodes, functions, symbols
    }
}

/// Map a BiDi event to (browsing context, what to record).
pub(crate) fn event(method: &str, p: &Value) -> Option<(String, LogEvent)> {
    match method {
        "log.entryAdded" => {
            let ctx = p["source"]["context"].as_str()?.to_string();
            let text = p["text"].as_str().unwrap_or("").to_string();
            match p["type"].as_str()? {
                "javascript" => Some((ctx, LogEvent::PageError(text))),
                "console" => {
                    let kind = match p["method"].as_str() { Some("warn") => "warning", Some(k) => k, None => "log" };
                    Some((ctx, LogEvent::Console(ConsoleMessage { kind: kind.to_string(), text })))
                }
                _ => None,
            }
        }
        "network.beforeRequestSent" => Some((
            p["context"].as_str()?.to_string(),
            LogEvent::Request(NetworkEntry {
                id: p["request"]["request"].as_str().unwrap_or("").to_string(),
                method: p["request"]["method"].as_str().unwrap_or("").to_string(),
                url: p["request"]["url"].as_str().unwrap_or("").to_string(),
                status: None, mime: None, failed: None,
            }),
        )),
        "network.responseCompleted" => Some((
            p["context"].as_str()?.to_string(),
            LogEvent::Response {
                id: p["request"]["request"].as_str().unwrap_or("").to_string(),
                status: p["response"]["status"].as_u64().map(|s| s as u16),
                mime: p["response"]["mimeType"].as_str().map(String::from),
            },
        )),
        "network.fetchError" => Some((
            p["context"].as_str()?.to_string(),
            LogEvent::Failed { id: p["request"]["request"].as_str().unwrap_or("").to_string(), error: p["errorText"].as_str().unwrap_or("failed").to_string() },
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_values_become_plain_json() {
        let v = json!({"type":"object","value":[
            ["ok", {"type":"boolean","value":true}],
            ["x", {"type":"number","value":100.5}],
            ["why", {"type":"undefined"}],
            ["list", {"type":"array","value":[{"type":"string","value":"a"},{"type":"number","value":"NaN"}]}],
            [{"type":"string","value":"nested"}, {"type":"object","value":[["n", {"type":"null"}]]}],
        ]});
        assert_eq!(decode_remote(&v), json!({"ok":true,"x":100.5,"why":null,"list":["a",null],"nested":{"n":null}}));
        assert_eq!(decode_remote(&json!({"type":"undefined"})), Value::Null);
    }

    #[test]
    fn unsupported_commands_fail_with_a_clear_message() {
        match translate("Input.insertText", &json!({}), Some("c1")) {
            Translated::Now(Err(e)) => assert!(e.contains("Input.insertText") && e.contains("Firefox"), "{e}"),
            _ => panic!("expected an immediate error"),
        }
    }

    #[test]
    fn evaluate_is_scoped_to_the_context_and_reshaped() {
        let Translated::Send { method, params, map } = translate("Runtime.evaluate", &json!({"expression":"1+1"}), Some("ctx-9")) else { panic!("expected a command") };
        assert_eq!(method, "script.evaluate");
        assert_eq!(params["target"], json!({"context":"ctx-9"}));
        let out = map(Ok(json!({"type":"success","result":{"type":"number","value":2},"realm":"r"}))).unwrap();
        assert_eq!(out, json!({"result":{"value":2}}));
        let Translated::Send { map, .. } = translate("Runtime.evaluate", &json!({"expression":"throw 1"}), Some("c")) else { panic!() };
        let out = map(Ok(json!({"type":"exception","exceptionDetails":{"text":"Error: no"}}))).unwrap();
        assert_eq!(out["exceptionDetails"]["exception"]["description"], "Error: no");
    }

    #[test]
    fn named_keys_use_webdriver_code_points() {
        assert_eq!(key_value("Enter"), "\u{E007}");
        assert_eq!(key_value("ArrowDown"), "\u{E015}");
        assert_eq!(key_value("a"), "a");
        assert_eq!(key_value(" "), " ");
    }

    #[test]
    fn events_map_to_page_logs() {
        let (ctx, ev) = event("log.entryAdded", &json!({"type":"console","method":"warn","text":"careful","source":{"context":"c1"}})).unwrap();
        assert_eq!(ctx, "c1");
        assert!(matches!(ev, LogEvent::Console(ConsoleMessage { ref kind, ref text }) if kind == "warning" && text == "careful"));
        let (_, ev) = event("log.entryAdded", &json!({"type":"javascript","level":"error","text":"Error: boom","source":{"context":"c1"}})).unwrap();
        assert!(matches!(ev, LogEvent::PageError(ref t) if t == "Error: boom"));
        assert!(event("network.responseCompleted", &json!({"context":null,"request":{"request":"1"},"response":{"status":200}})).is_none());
        assert!(event("browsingContext.load", &json!({})).is_none());
    }
}
