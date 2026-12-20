//! `lum mcp`: a Model Context Protocol server on stdio (JSON-RPC 2.0, one message per line), so an AI agent can
//! look at and drive a Lumen phone (D21/D24). Every tool call uses a fresh bridge session.

use crate::{Hold, try_call, try_connect};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

fn tools() -> Value {
    let obj = |props: Value, req: &[&str]| json!({"type": "object", "properties": props, "required": req, "additionalProperties": false});
    json!([
        {"name": "phone_info", "description": "Lumen phone identity (HELLO) and system info: kernel, uptime, memory.",
         "inputSchema": obj(json!({}), &[])},
        {"name": "phone_run", "description": "Run a command on the phone. Built-ins: ls cat ps dmesg mount uname info rm mkdir mv kill; anything else is executed as a binary path. Returns stdout, stderr and exit status.",
         "inputSchema": obj(json!({"argv": {"type": "array", "items": {"type": "string"}, "description": "command and arguments"}}), &["argv"])},
        {"name": "phone_screenshot", "description": "What the phone screen shows now (PNG).",
         "inputSchema": obj(json!({"scale": {"type": "integer", "description": "downscale factor 1-8, default 2"}}), &[])},
        {"name": "phone_logs", "description": "The last lines of the phone's kernel log (Lumen services log there too).",
         "inputSchema": obj(json!({"lines": {"type": "integer", "description": "default 100"}, "filter": {"type": "string", "description": "only lines containing this text"}}), &[])},
        {"name": "phone_tap", "description": "Tap the phone screen at display pixel x,y (origin top left; phone_info and phone_screenshot at scale 1 show the size). Goes through a virtual touchscreen, like a finger.",
         "inputSchema": obj(json!({"x": {"type": "number"}, "y": {"type": "number"}, "ms": {"type": "integer", "description": "how long the finger stays down, default 60"}}), &["x", "y"])},
        {"name": "phone_swipe", "description": "Drag one finger in a straight line from x1,y1 to x2,y2 (display pixels) over ms milliseconds (default 300). Scrolls, swipes and drags.",
         "inputSchema": obj(json!({"x1": {"type": "number"}, "y1": {"type": "number"}, "x2": {"type": "number"}, "y2": {"type": "number"}, "ms": {"type": "integer"}}), &["x1", "y1", "x2", "y2"])},
        {"name": "phone_key", "description": "Press a phone key (down then up), or only down/up to hold it.",
         "inputSchema": obj(json!({"key": {"type": "string", "enum": input_keys()}, "action": {"type": "string", "enum": ["press", "down", "up"]}}), &["key"])},
        {"name": "phone_input", "description": "The decoded touch and key events the phone received (real fingers and injected ones alike), with its input devices: those of the last `recent` seconds, then any arriving during the next `seconds`. Use after phone_tap/phone_swipe to check what arrived, or with seconds to watch what the user touches.",
         "inputSchema": obj(json!({"recent": {"type": "number", "description": "seconds back, default 10"}, "seconds": {"type": "number", "description": "seconds to keep listening, default 0, at most 60"}}), &[])},
        {"name": "phone_push", "description": "Copy a file from this computer to the phone.",
         "inputSchema": obj(json!({"local": {"type": "string"}, "remote": {"type": "string"}}), &["local", "remote"])},
        {"name": "phone_pull", "description": "Copy a file from the phone to this computer.",
         "inputSchema": obj(json!({"remote": {"type": "string"}, "local": {"type": "string"}}), &["remote", "local"])},
        {"name": "phone_reboot", "description": "Reboot the phone (optionally into bootloader or recovery).",
         "inputSchema": obj(json!({"target": {"type": "string", "enum": ["", "bootloader", "recovery"]}}), &[])}
    ])
}

fn input_keys() -> Vec<&'static str> {
    input::codes::KEY_NAMES.iter().map(|&(n, _)| n).collect()
}

fn text(t: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": t}], "isError": is_error})
}

/// Runs one bridge request; returns (status, stdout, stderr).
fn bridge(
    tcp: Option<&str>,
    words: &[&str],
    input: Option<Box<dyn io::Read + Send>>,
) -> Result<(i32, Vec<u8>, String), String> {
    let mut c = try_connect(tcp)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = try_call(&mut c, words, input, &mut out, &mut err)?;
    Ok((status, out, String::from_utf8_lossy(&err).into_owned()))
}

fn call_tool(tcp: Option<&str>, name: &str, a: &Value) -> Value {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let r = match name {
        "phone_info" => (|| {
            let mut c = try_connect(tcp)?;
            let (mut out, mut err) = (Vec::new(), Vec::new());
            try_call(&mut c, &["run", "info"], None, &mut out, &mut err)?;
            Ok(text(format!("{}{}", c.hello, String::from_utf8_lossy(&out)), false))
        })(),
        "phone_run" => {
            let argv: Vec<String> = a
                .get("argv")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if argv.is_empty() {
                return text("argv is empty".into(), true);
            }
            let mut words = vec!["run"];
            words.extend(argv.iter().map(String::as_str));
            bridge(tcp, &words, None).map(|(st, out, err)| {
                text(
                    format!("exit status {st}\n--- stdout\n{}\n--- stderr\n{err}", String::from_utf8_lossy(&out)),
                    st != 0,
                )
            })
        }
        "phone_screenshot" => {
            let k = a.get("scale").and_then(Value::as_u64).unwrap_or(2).to_string();
            bridge(tcp, &["shot", &k], None).map(|(st, png, err)| {
                if st == 0 {
                    json!({"content": [{"type": "image", "data": base64(&png), "mimeType": "image/png"}]})
                } else {
                    text(err, true)
                }
            })
        }
        "phone_logs" => {
            let n = a.get("lines").and_then(Value::as_u64).unwrap_or(100) as usize;
            let filter = s("filter");
            bridge(tcp, &["run", "dmesg"], None).map(|(_, out, err)| {
                let all = String::from_utf8_lossy(&out);
                let lines: Vec<&str> = all.lines().filter(|l| l.contains(&filter)).collect();
                text(format!("{}{err}", lines[lines.len().saturating_sub(n)..].join("\n")), false)
            })
        }
        "phone_tap" | "phone_swipe" => {
            let n = |k: &str| a.get(k).and_then(Value::as_f64).map(|v| v.to_string());
            let keys: &[&str] = if name == "phone_tap" { &["x", "y"] } else { &["x1", "y1", "x2", "y2"] };
            let mut words = vec![name.trim_start_matches("phone_").to_string()];
            for k in keys {
                match n(k) {
                    Some(v) => words.push(v),
                    None => return text(format!("{k} is required and must be a number"), true),
                }
            }
            if let Some(ms) = a.get("ms").and_then(Value::as_u64) {
                words.push(ms.to_string());
            }
            let w: Vec<&str> = words.iter().map(String::as_str).collect();
            bridge(tcp, &w, None).map(|(st, _, err)| text(err.trim().trim_start_matches("lum: ").to_string(), st != 0))
        }
        "phone_key" => {
            let key = s("key");
            let mut w = vec!["key", key.as_str()];
            let action = s("action");
            if action == "down" || action == "up" {
                w.push(&action);
            }
            bridge(tcp, &w, None).map(|(st, _, err)| text(err.trim().trim_start_matches("lum: ").to_string(), st != 0))
        }
        "phone_input" => {
            let secs = a.get("seconds").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 60.0);
            let recent = a.get("recent").and_then(Value::as_f64).unwrap_or(10.0).clamp(0.0, 3600.0);
            let hold = Hold(Some(std::time::Duration::from_secs_f64(secs)));
            let ms = ((recent * 1000.0) as u64).to_string();
            bridge(tcp, &["input", &ms], Some(Box::new(hold)))
                .map(|(st, out, err)| text(format!("{}{err}", String::from_utf8_lossy(&out)), st != 0))
        }
        "phone_push" => match std::fs::File::open(s("local")) {
            Ok(f) => {
                use std::os::unix::fs::PermissionsExt;
                let mode = f.metadata().map_or(0o644, |m| m.permissions().mode() & 0o7777);
                bridge(tcp, &["push", &s("remote"), &format!("{mode:o}")], Some(Box::new(f)))
                    .map(|(st, _, err)| text(if st == 0 { "pushed".into() } else { err }, st != 0))
            }
            Err(e) => Err(format!("{}: {e}", s("local"))),
        },
        "phone_pull" => bridge(tcp, &["pull", &s("remote")], None).and_then(|(st, data, err)| {
            if st != 0 {
                return Ok(text(err, true));
            }
            std::fs::write(s("local"), &data).map_err(|e| e.to_string())?;
            Ok(text(format!("{} bytes → {}", data.len(), s("local")), false))
        }),
        "phone_reboot" => {
            let t = s("target");
            let words: Vec<&str> = if t.is_empty() { vec!["reboot"] } else { vec!["reboot", &t] };
            bridge(tcp, &words, None).map(|(st, _, err)| text(if st == 0 { "rebooting".into() } else { err }, st != 0))
        }
        _ => unreachable!("checked by the caller"),
    };
    r.unwrap_or_else(|e| text(e, true))
}

/// Spec revisions this server implements: 2026-07-28 is stateless (`server/discover`, version in every request's
/// `_meta`); the older ones use the `initialize` handshake. Newest first.
const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const INSTRUCTIONS: &str =
    "Tools to inspect and drive a Lumen OS phone, over USB or (LUM_NET / LUM_NET_FILE) over Wi-Fi.";

type RpcError = (i64, String, Value);

fn server_info() -> Value {
    json!({"name": "lum", "version": env!("CARGO_PKG_VERSION")})
}

fn supported() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

/// One request → result or JSON-RPC error. `legacy` is set once a client used `initialize` (the era is a property
/// of the process).
fn handle(tcp: Option<&str>, method: &str, params: &Value, legacy: &mut bool) -> Result<Value, RpcError> {
    let requested = params.get("_meta").and_then(|m| m.get(VERSION_KEY)).and_then(Value::as_str);
    if let Some(v) = requested
        && v != MODERN
    {
        return Err((-32022, "Unsupported protocol version".into(), json!({"supported": [MODERN], "requested": v})));
    }
    let modern = requested.is_some();
    let mut result = match method {
        "initialize" => {
            *legacy = true;
            // Legacy negotiation: echo the client's version if we implement it, else offer our newest legacy one.
            let want = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let v = LEGACY.iter().find(|&&l| l == want).copied().unwrap_or(LEGACY[0]);
            json!({"protocolVersion": v, "capabilities": {"tools": {}}, "serverInfo": server_info(),
                   "instructions": INSTRUCTIONS})
        }
        "server/discover" => json!({"supportedVersions": supported(), "capabilities": {"tools": {}},
                                     "instructions": INSTRUCTIONS, "ttlMs": 3_600_000, "cacheScope": "public"}),
        "ping" if *legacy => json!({}),
        "tools/list" => json!({"tools": tools(), "ttlMs": 300_000, "cacheScope": "public"}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if !tools().as_array().into_iter().flatten().any(|t| t["name"] == name) {
                return Err((-32602, format!("unknown tool: {name}"), Value::Null));
            }
            call_tool(tcp, name, params.get("arguments").unwrap_or(&Value::Null))
        }
        m => return Err((-32601, format!("method not found: {m}"), Value::Null)),
    };
    if modern || method == "server/discover" {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": server_info()});
    }
    Ok(result)
}

/// MCP over stdio: one JSON-RPC message per line; stdout carries only MCP messages, diagnostics go to stderr.
pub fn serve(tcp: Option<String>) -> i32 {
    let mut stdout = io::stdout();
    let mut legacy = false;
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let reply = match serde_json::from_str::<Value>(&line) {
            Err(e) => {
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}})
            }
            Ok(msg) => {
                let Some(id) = msg.get("id").cloned() else { continue }; // notifications get no answer
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                match handle(tcp.as_deref(), method, &params, &mut legacy) {
                    Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    Err((code, message, data)) => {
                        let mut e = json!({"code": code, "message": message});
                        if !data.is_null() {
                            e["data"] = data;
                        }
                        json!({"jsonrpc": "2.0", "id": id, "error": e})
                    }
                }
            }
        };
        if writeln!(stdout, "{reply}").and_then(|_| stdout.flush()).is_err() {
            break;
        }
    }
    0
}

fn base64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    fn meta(v: &str) -> Value {
        json!({"_meta": {"io.modelcontextprotocol/protocolVersion": v, "io.modelcontextprotocol/clientCapabilities": {}}})
    }

    #[test]
    fn modern_discover_and_version_errors() {
        let mut legacy = false;
        let d = super::handle(None, "server/discover", &meta("2026-07-28"), &mut legacy).unwrap();
        assert_eq!(d["resultType"], "complete");
        assert_eq!(d["supportedVersions"][0], "2026-07-28");
        let e = super::handle(None, "tools/list", &meta("1900-01-01"), &mut legacy).unwrap_err();
        assert_eq!(e.0, -32022);
        let t = super::handle(None, "tools/list", &meta("2026-07-28"), &mut legacy).unwrap();
        assert_eq!(t["resultType"], "complete");
        assert!(t["ttlMs"].is_number());
        assert_eq!(super::handle(None, "tools/call", &json!({"name": "nope"}), &mut legacy).unwrap_err().0, -32602);
        assert_eq!(super::handle(None, "ping", &meta("2026-07-28"), &mut legacy).unwrap_err().0, -32601);
    }

    #[test]
    fn legacy_negotiation() {
        let mut legacy = false;
        let r = super::handle(None, "initialize", &json!({"protocolVersion": "2025-06-18"}), &mut legacy).unwrap();
        assert_eq!(r["protocolVersion"], "2025-06-18");
        let r = super::handle(None, "initialize", &json!({"protocolVersion": "2024-01-01"}), &mut legacy).unwrap();
        assert_eq!(r["protocolVersion"], "2025-11-25");
        assert!(legacy && super::handle(None, "ping", &Value::Null, &mut legacy).is_ok());
    }

    #[test]
    fn base64_vectors() {
        assert_eq!(super::base64(b"Ma"), "TWE=");
        assert_eq!(super::base64(b"Man"), "TWFu");
        assert_eq!(super::base64(b"M"), "TQ==");
    }
}
