//! Protocol-level tests: drive `cinecut mcp` over stdio exactly like an MCP client would.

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
}

impl Client {
    fn start(dir: &std::path::Path, extra: &[&str]) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cinecut"))
            .arg("mcp")
            .args([
                "--root",
                &dir.to_string_lossy(),
                "--cache",
                &dir.join(".cache").to_string_lossy(),
            ])
            .args(extra)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn cinecut mcp");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            stdin,
            out,
            next: 1,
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
    assert_eq!(init["result"]["serverInfo"]["name"], "cinecut");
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
    assert_eq!(
        c.request("server/discover", json!({}))["error"]["code"],
        -32601
    );
    assert_eq!(
        c.request("tools/call", json!({ "name": "nope", "arguments": {} }))["error"]["code"],
        -32602
    );
    // Tool errors are results with isError, so the model can read and correct them.
    let r = c.call("eval", json!({ "code": "x = trim(" }));
    assert_eq!(r["isError"], true);
    assert!(text(&r).contains("line 1:"), "{r}");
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
    let r = c.recv();
    assert_eq!(r["id"], id);
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "cancellation took {:?}",
        t0.elapsed()
    );
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(text(&r["result"]).contains("cancelled"), "{r}");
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
