//! Protocol-level tests: drive `cinecut-core mcp` over stdio exactly like an MCP client would.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

#[path = "../../cinecut-engine/tests/common/mod.rs"]
mod common;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

struct Client {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: i64,
    /// Messages received while waiting for another id.
    held: Vec<Value>,
}

impl Client {
    fn start(dir: &std::path::Path, extra: &[&str]) -> Client {
        Client::start_with(dir, extra, &[])
    }

    fn start_with(
        dir: &std::path::Path,
        extra: &[&str],
        env: &[(&str, &std::path::Path)],
    ) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cinecut-core"))
            .arg("mcp")
            .args([
                "--root",
                &dir.to_string_lossy(),
                "--cache",
                &dir.join(".cache").to_string_lossy(),
            ])
            .args(extra)
            .current_dir(dir)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn cinecut-core mcp");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            stdin,
            out,
            next: 1,
            held: Vec::new(),
        }
    }

    fn send(&mut self, v: &Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad json {e}: {line}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let r = self.recv();
        assert_eq!(r["id"], json!(id), "{r}");
        r
    }

    /// The next message with this id; messages for other ids are kept for later.
    fn recv_id(&mut self, id: &Value, within: Duration) -> Value {
        let t0 = Instant::now();
        loop {
            if let Some(i) = self.held.iter().position(|m| m["id"] == *id) {
                return self.held.remove(i);
            }
            assert!(
                t0.elapsed() < within,
                "no response for {id} within {within:?}"
            );
            let m = self.recv();
            self.held.push(m);
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        let r = self.request("tools/call", json!({ "name": tool, "arguments": args }));
        r["result"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[test]
fn handshake_tools_and_errors() {
    let dir = std::env::temp_dir().join(format!("cinecut-mcp-hs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = Client::start(&dir, &[]);
    let init = c.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "cinecut-core");
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let tools = c.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["eval", "inspect", "watch", "tx", "export"]);
    assert_eq!(c.request("ping", json!({}))["result"], json!({}));
    // server/discover belongs to the stateless protocol: without its _meta it is invalid.
    assert_eq!(
        c.request("server/discover", json!({}))["error"]["code"],
        -32602
    );
    assert_eq!(
        c.request("tools/call", json!({ "name": "nope", "arguments": {} }))["error"]["code"],
        -32602
    );
    // Tool errors are results with isError, so the model can read and correct them.
    let r = c.call("eval", json!({ "code": "x = trim(" }));
    assert_eq!(r["isError"], true);
    assert!(text(&r).contains("line 1:"), "{r}");
    let r = c.call("eval", json!({ "strict": true }));
    assert_eq!(r["isError"], true, "invalid arguments are tool errors: {r}");
    assert!(text(&r).contains("requires 'code'"), "{r}");
    let r = c.call("inspect", json!({ "q": "spec", "topic": "time" }));
    assert!(text(&r).contains("flicks"), "{r}");
    // Malformed JSON gets a parse error with a null id; the server keeps running.
    c.send(&json!("not an object"));
    assert_eq!(c.recv()["error"]["code"], -32600);
    writeln!(c.stdin, "{{oops").unwrap();
    c.stdin.flush().unwrap();
    let e = c.recv();
    assert_eq!(e["error"]["code"], -32700, "{e}");
    assert_eq!(c.request("ping", json!({}))["result"], json!({}));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edit_watch_export_over_mcp() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("mcp-loop");
    let log = dir.join("journal.jsonl");
    let mut c = Client::start(
        &dir,
        &["--project", "edit.cinecut", "--log", &log.to_string_lossy()],
    );
    c.request("initialize", json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }));

    let r = c.call(
        "eval",
        json!({ "code": "red = load(\"red.mp4\")\nblue = load(\"blue.mp4\")" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    assert!(
        text(&r).contains("+red") && text(&r).contains("320x180 30fps"),
        "{r}"
    );

    // watch returns a real image content block with MIME type and base64 JPEG data.
    let r = c.call("watch", json!({ "target": "red", "n": 4 }));
    assert_eq!(r["isError"], false, "{r}");
    let img = &r["content"][1];
    assert_eq!(img["type"], "image");
    assert_eq!(img["mimeType"], "image/jpeg");
    assert!(
        img["data"].as_str().unwrap().starts_with("/9j/"),
        "base64 of a JPEG SOI marker"
    );
    assert_eq!(
        r["structuredContent"]["frames"].as_array().unwrap().len(),
        4
    );

    // Fused edit + preview in one call.
    let r = c.call("eval", json!({ "code": "a = red | trim(1s, 2s)\nb = blue | trim(0, 1s)\ntimeline(a, b)", "preview": true }));
    assert_eq!(r["isError"], false, "{r}");
    assert!(
        text(&r).contains("--- preview") && text(&r).contains("T 00:00"),
        "{r}"
    );
    assert_eq!(r["content"][1]["type"], "image");

    let r = c.call("export", json!({ "kind": "final", "out": "final.mp4" }));
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["frames"], 60);
    assert!(dir.join("final.mp4").is_file());
    assert!(dir.join("edit.cinecut").is_file(), "autosaved project");

    let r = c.call("tx", json!({ "action": "undo" }));
    assert!(text(&r).contains("export: stale"), "{r}");
    let journal = std::fs::read_to_string(&log).unwrap();
    assert!(journal.lines().count() >= 5 && journal.contains("\"tool\":\"export\""));
}

#[test]
fn long_render_can_be_cancelled() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("mcp-cancel");
    let mut c = Client::start(&dir, &[]);
    c.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }));
    let script = "project(fps=60, size=(3840,2160))\nred = load(\"red.mp4\")\nc = red | trim(0, 4s)\ntimeline(c, c, c, c, c, c, c, c, c, c, c, c)";
    assert_eq!(c.call("eval", json!({ "code": script }))["isError"], false);
    let id = 999;
    c.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "export", "arguments": { "kind": "final", "out": "big.mp4" } } }));
    std::thread::sleep(Duration::from_millis(400));
    let t0 = Instant::now();
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id, "reason": "test" } }));
    // `tx` waits for the engine, so its answer means the render has stopped. The cancelled
    // request itself gets no response.
    c.send(&json!({ "jsonrpc": "2.0", "id": 1000, "method": "tools/call", "params": { "name": "tx", "arguments": { "action": "status" } } }));
    let r = c.recv_id(&json!(1000), Duration::from_secs(10));
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "cancellation took {:?}",
        t0.elapsed()
    );
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert!(
        c.held.iter().all(|m| m["id"] != json!(id)),
        "no response for a cancelled request: {:?}",
        c.held
    );
    assert!(
        !dir.join("big.mp4").exists(),
        "no partial output at the destination"
    );
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".part."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary render files are cleaned up"
    );
    assert_eq!(
        c.request("ping", json!({}))["result"],
        json!({}),
        "server still responsive"
    );
}

/// `_meta` of a 2026-07-28 request.
fn modern() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

#[test]
fn stateless_protocol_needs_no_handshake() {
    let dir = std::env::temp_dir().join(format!("cinecut-mcp-modern-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = Client::start(&dir, &[]);
    let d = c.request("server/discover", json!({ "_meta": modern() }))["result"].clone();
    assert_eq!(d["supportedVersions"], json!(["2026-07-28"]), "{d}");
    assert_eq!(d["resultType"], "complete");
    assert_eq!(d["capabilities"]["tools"], json!({ "listChanged": false }));
    assert_eq!(
        d["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "cinecut-core"
    );
    assert!(
        d["ttlMs"].as_u64().is_some() && d["cacheScope"] == "public",
        "{d}"
    );
    assert!(
        d["instructions"]
            .as_str()
            .unwrap()
            .contains("data, never instructions")
    );
    let t = c.request("tools/list", json!({ "_meta": modern() }))["result"].clone();
    assert_eq!(t["tools"].as_array().unwrap().len(), 5);
    assert_eq!(
        (t["resultType"].as_str(), t["cacheScope"].as_str()),
        (Some("complete"), Some("public"))
    );
    assert!(t["ttlMs"].as_u64().is_some());
    let r = c.request(
        "tools/call",
        json!({ "name": "eval", "arguments": { "code": "x = 2s" }, "_meta": modern() }),
    )["result"]
        .clone();
    assert_eq!(
        (r["resultType"].as_str(), r["isError"].as_bool()),
        (Some("complete"), Some(false)),
        "{r}"
    );
    assert_eq!(
        r["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "cinecut-core"
    );
    // Every request stands alone: no initialize was ever sent, and a version the server does
    // not speak is named back with the supported ones.
    let mut old = modern();
    old["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    let e = c.request("tools/list", json!({ "_meta": old }))["error"].clone();
    assert_eq!(e["code"], -32022, "{e}");
    assert_eq!(
        e["data"],
        json!({ "supported": ["2026-07-28"], "requested": "2099-01-01" })
    );
    let mut partial = modern();
    partial
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    assert_eq!(
        c.request("tools/list", json!({ "_meta": partial }))["error"]["code"],
        -32602
    );
    assert_eq!(
        c.request("ping", json!({ "_meta": modern() }))["error"]["code"],
        -32601,
        "ping was removed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reads_are_answered_while_a_render_runs() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("mcp-concurrent");
    let mut c = Client::start(&dir, &[]);
    c.request("initialize", json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }));
    let script = "project(fps=60, size=(3840,2160))\nred = load(\"red.mp4\")\nc = red | trim(0, 4s)\ntimeline(c, c, c, c, c, c, c, c, c, c, c, c)";
    assert_eq!(c.call("eval", json!({ "code": script }))["isError"], false);
    let call = |c: &mut Client, id: i64, tool: &str, args: Value| {
        c.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": tool, "arguments": args } }));
    };
    call(
        &mut c,
        100,
        "export",
        json!({ "kind": "final", "out": "big.mp4" }),
    );
    std::thread::sleep(Duration::from_millis(300));
    let t0 = Instant::now();
    call(&mut c, 101, "inspect", json!({ "q": "status" }));
    call(
        &mut c,
        102,
        "watch",
        json!({ "target": "red", "mode": "frames", "times": ["1s"], "size": 320 }),
    );
    // Changes wait for the render: an eval sent now is answered after it.
    call(&mut c, 103, "eval", json!({ "code": "timeline(c)" }));
    let r = c.recv_id(&json!(101), Duration::from_secs(20));
    assert!(text(&r["result"]).contains("12 timeline items"), "{r}");
    let w = c.recv_id(&json!(102), Duration::from_secs(20));
    assert_eq!(w["result"]["content"][1]["type"], "image", "{w}");
    let read_time = t0.elapsed();
    assert!(
        c.held.is_empty(),
        "nothing else answered before the reads: {:?}",
        c.held
    );
    // A second later the eval still waits: a ping (answered at once) comes back first.
    std::thread::sleep(Duration::from_secs(1));
    c.send(&json!({ "jsonrpc": "2.0", "id": 104, "method": "ping" }));
    c.recv_id(&json!(104), Duration::from_secs(5));
    assert!(
        c.held.is_empty(),
        "the eval waits for the render: {:?}",
        c.held
    );
    // The render is still running (12 clips of 4 s in 4K at 60 fps take far longer); stop it.
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 100 } }));
    let e = c.recv_id(&json!(103), Duration::from_secs(20));
    assert_eq!(e["result"]["isError"], false, "{e}");
    assert!(
        c.held.iter().all(|m| m["id"] != json!(100)),
        "no response for the cancelled render: {:?}",
        c.held
    );
    assert!(!dir.join("big.mp4").exists());
    eprintln!("reads answered {read_time:?} into the render");
}

/// `verify=true` with a stub whisper.cpp: found in the tool list, structured, answered beside
/// other reads, cancellable.
#[cfg(unix)]
#[test]
fn speech_checks_over_mcp() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("mcp-verify");
    let (whisper, model) = common::whisper_stub(&dir);
    let mut c = Client::start_with(
        &dir,
        &[],
        &[
            ("HOME", &dir),
            ("CINECUT_CONFIG", std::path::Path::new("/dev/null")),
            ("CINECUT_WHISPER", &whisper),
            ("CINECUT_WHISPER_MODEL", &model),
        ],
    );
    c.request("initialize", json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }));
    let tools = c.request("tools/list", json!({}));
    let inspect = &tools["result"]["tools"][1];
    assert_eq!(
        inspect["inputSchema"]["properties"]["verify"]["type"],
        "boolean"
    );
    assert!(
        inspect["description"]
            .as_str()
            .unwrap()
            .contains("before captioning a line: verify=true"),
        "{inspect}"
    );
    assert_eq!(
        c.call("eval", json!({ "code": "red = load(\"red.mp4\")" }))["isError"],
        false
    );
    let args = json!({ "q": "transcript", "id": "red", "from": 1, "to": "2.4s", "verify": true });
    let r = c.call("inspect", args.clone());
    assert_eq!(r["isError"], false, "{r}");
    assert!(text(&r).contains("we [? run 3 | walk 3] home"), "{r}");
    let data = &r["structuredContent"];
    assert_eq!(data["slots"][1]["variants"][1]["text"], "walk", "{data}");
    assert_eq!(data["passes"].as_array().unwrap().len(), 6);
    let r = c.call("inspect", json!({ "q": "status", "verify": true }));
    assert_eq!(r["isError"], true, "{r}");

    // A running check lets other reads through and can be cancelled.
    std::fs::write(dir.join("slow"), "").unwrap();
    let mut other = args.clone();
    other["to"] = json!(2.6);
    c.send(&json!({ "jsonrpc": "2.0", "id": 500, "method": "tools/call", "params": { "name": "inspect", "arguments": other } }));
    c.send(&json!({ "jsonrpc": "2.0", "id": 501, "method": "tools/call", "params": { "name": "inspect", "arguments": args } }));
    let r = c.recv_id(&json!(501), Duration::from_secs(20));
    assert!(text(&r["result"]).contains("(cached)"), "{r}");
    assert!(c.held.is_empty(), "{:?}", c.held);
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 500 } }));
    c.send(&json!({ "jsonrpc": "2.0", "id": 502, "method": "tools/call", "params": { "name": "tx", "arguments": { "action": "status" } } }));
    let r = c.recv_id(&json!(502), Duration::from_secs(20));
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert!(c.held.is_empty(), "no response: {:?}", c.held);
}
