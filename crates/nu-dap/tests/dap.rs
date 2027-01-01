//! End-to-end integration tests: spawn the built `nu` binary in adapter mode
//! (`nu --dap`) and drive it over the Debug Adapter Protocol against the
//! scripts in `tests/fixtures/`.
//!
//! The fixtures are test inputs, not documentation: assertions below pin exact
//! line numbers in them, so they live here rather than in `example/` (which is
//! a curated, freely editable showcase for users).
//!
//! This harness plays the "editor" side of DAP. Pure-logic unit tests live
//! inline in the library modules; these cover protocol behaviour end to end
//! (real engine, real pauses, real stepping) — the full correctness suite.

#![allow(clippy::unwrap_used)] // tests

#[macro_use]
extern crate nu_test_support;
use nu_test_support::harness::main;

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nu_test_support::prelude::*;
use nu_utils::time::Instant;
use serde_json::{Value, json};

/// Absolute path to a fixture script (in this crate's `tests/fixtures/` dir).
fn example(name: &str) -> String {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push(name);
    p.to_string_lossy().into_owned()
}

/// A minimal DAP client over the adapter's stdio.
struct Dap {
    child: Arc<Mutex<Child>>,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    seq: i64,
    pending: Vec<Value>,
    alive: Arc<AtomicBool>,
    /// The `setBreakpoints` response [`Dap::start_configure_first`] swallowed.
    last_set_breakpoints: Value,
}

impl Dap {
    /// `nu --dap`: the adapter is embedded in the main binary, so there is no
    /// separate `nu-dap` executable to spawn. Tests that use this must declare
    /// `#[deps(NU)]` so the harness builds `nu` first.
    ///
    /// `--no-config-file` keeps runs hermetic: the adapter evaluates the user's
    /// startup files like any other `nu`, and a dev machine's config.nu must not
    /// leak into assertions. `spawn_with_args` opts back in.
    fn command() -> Command {
        let mut command = Command::new(NU.path());
        command.args(["--dap", "--no-config-file"]);
        command
    }

    fn spawn() -> Dap {
        Self::spawn_command(Self::command())
    }

    /// Spawn `nu --dap <args>` without the hermetic `--no-config-file`.
    fn spawn_with_args<I, S>(args: I) -> Dap
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(NU.path());
        command.arg("--dap").args(args);
        Self::spawn_command(command)
    }

    fn spawn_with_env(key: &str, value: impl AsRef<OsStr>) -> Dap {
        let mut command = Self::command();
        command.env(key, value);
        Self::spawn_command(command)
    }

    fn spawn_command(mut command: Command) -> Dap {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn nu --dap");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        let alive = Arc::new(AtomicBool::new(true));

        // Watchdog: kill the process if a test hangs, so a regression fails
        // (stdout EOF) instead of blocking `cargo test` forever.
        {
            let child = Arc::clone(&child);
            let alive = Arc::clone(&alive);
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(60);
                while Instant::now() < deadline {
                    if !alive.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                let _ = child.lock().unwrap().kill();
            });
        }

        Dap {
            child,
            stdin,
            out,
            seq: 0,
            pending: Vec::new(),
            alive,
            last_set_breakpoints: Value::Null,
        }
    }

    fn send(&mut self, command: &str, arguments: Value) {
        self.seq += 1;
        let msg = json!({
            "seq": self.seq, "type": "request",
            "command": command, "arguments": arguments,
        });
        let payload = serde_json::to_vec(&msg).unwrap();
        write!(self.stdin, "Content-Length: {}\r\n\r\n", payload.len()).unwrap();
        self.stdin.write_all(&payload).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read_one(&mut self) -> Option<Value> {
        let mut len = None;
        loop {
            let mut line = String::new();
            if self.out.read_line(&mut line).ok()? == 0 {
                return None; // EOF
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(rest) = line.strip_prefix("Content-Length:") {
                len = rest.trim().parse::<usize>().ok();
            }
        }
        let len = len?;
        let mut buf = vec![0u8; len];
        self.out.read_exact(&mut buf).ok()?;
        serde_json::from_slice(&buf).ok()
    }

    /// First message (queued or freshly read) matching `pred`; others queue.
    fn recv_until(&mut self, pred: impl Fn(&Value) -> bool) -> Option<Value> {
        if let Some(i) = self.pending.iter().position(&pred) {
            return Some(self.pending.remove(i));
        }
        loop {
            let m = self.read_one()?;
            if pred(&m) {
                return Some(m);
            }
            self.pending.push(m);
        }
    }

    fn response(&mut self, command: &str) -> Value {
        let c = command.to_string();
        self.recv_until(|m| m["type"] == "response" && m["command"] == c.as_str())
            .expect("response")
    }

    fn event(&mut self, event: &str) -> Value {
        let e = event.to_string();
        self.recv_until(|m| m["type"] == "event" && m["event"] == e.as_str())
            .expect("event")
    }

    fn stop_or_term(&mut self) -> Value {
        self.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "stopped" || m["event"] == "terminated")
        })
        .expect("stopped/terminated")
    }

    fn initialize(&mut self) -> Value {
        self.send("initialize", json!({ "adapterID": "nushell" }));
        let resp = self.response("initialize");
        self.event("initialized");
        resp
    }

    /// initialize + launch + setBreakpoints + configurationDone.
    fn start(&mut self, script: &str, launch_extra: Value, bps: &[i64]) {
        self.initialize();
        let mut args = json!({ "program": script, "stopOnEntry": false });
        merge(&mut args, launch_extra);
        self.send("launch", args);
        self.response("launch");
        if !bps.is_empty() {
            self.send(
                "setBreakpoints",
                json!({
                    "source": { "path": script },
                    "breakpoints": bps.iter().map(|l| json!({ "line": l })).collect::<Vec<_>>(),
                }),
            );
            self.response("setBreakpoints");
        }
        self.send("configurationDone", json!({}));
        self.response("configurationDone");
    }

    fn top_line(&mut self) -> i64 {
        self.send("stackTrace", json!({ "threadId": 1 }));
        let r = self.response("stackTrace");
        r["body"]["stackFrames"][0]["line"].as_i64().unwrap_or(0)
    }

    fn top_frame_name(&mut self) -> String {
        self.send("stackTrace", json!({ "threadId": 1 }));
        let r = self.response("stackTrace");
        r["body"]["stackFrames"][0]["name"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    /// Locals (scope ref 1) as name -> rendered value.
    fn locals(&mut self) -> std::collections::HashMap<String, String> {
        self.variables(1)
    }

    fn variables(&mut self, reference: i64) -> std::collections::HashMap<String, String> {
        self.send("variables", json!({ "variablesReference": reference }));
        let r = self.response("variables");
        r["body"]["variables"]
            .as_array()
            .map(|vs| {
                vs.iter()
                    .map(|v| {
                        (
                            v["name"].as_str().unwrap_or("").to_string(),
                            v["value"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Configure first, `launch` last: the order the README documents.
    /// [`Dap::start`] covers VS Code's.
    fn start_configure_first(&mut self, script: &str, bps: &[i64]) {
        self.initialize();
        self.send(
            "setBreakpoints",
            json!({
                "source": { "path": script },
                "breakpoints": bps.iter().map(|l| json!({ "line": l })).collect::<Vec<_>>(),
            }),
        );
        let resp = self.response("setBreakpoints");
        self.send("configurationDone", json!({}));
        self.response("configurationDone");
        self.send("launch", json!({ "program": script, "stopOnEntry": false }));
        self.response("launch");
        self.last_set_breakpoints = resp;
    }

    fn cont(&mut self) {
        self.send("continue", json!({ "threadId": 1 }));
        self.response("continue");
    }

    /// Everything the program writes until it terminates, both categories.
    fn output_until_terminated(&mut self) -> String {
        let mut out = String::new();
        loop {
            let ev = self
                .recv_until(|m| {
                    m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
                })
                .expect("output or terminated");
            if ev["event"] == "terminated" {
                return out;
            }
            out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
        }
    }
}

impl Drop for Dap {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.child.lock().unwrap().kill();
    }
}

/// Shallow-merge object `b` into `a`.
fn merge(a: &mut Value, b: Value) {
    if let (Some(a), Some(b)) = (a.as_object_mut(), b.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
}

// --------------------------------------------------------------------------

#[test]
#[deps(NU)]
fn initialize_advertises_capabilities() {
    let mut d = Dap::spawn();
    let resp = d.initialize();
    let caps = &resp["body"];
    assert_eq!(caps["supportsConfigurationDoneRequest"], true);
    assert_eq!(caps["supportsConditionalBreakpoints"], true);
    assert_eq!(caps["supportsExceptionInfoRequest"], true);
    assert_eq!(caps["supportsStepBack"], true, "time travel advertised");
    assert_eq!(caps["supportsRestartRequest"], true);
    // What makes inline breakpoints usable: the client asks
    // `breakpointLocations` which columns a line offers. There is no
    // capability for column breakpoints themselves -- `column` is just an
    // optional field on `SourceBreakpoint` that an adapter may honour.
    assert_eq!(caps["supportsBreakpointLocationsRequest"], true);
}

#[test]
#[deps(NU)]
fn breakpoints_scopes_variables_and_visualize() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[17]);

    // The IR panel event is emitted just before `stopped`, with the current
    // instruction index present in the listing.
    let ir = d.event("nuDapIr");
    let idx = ir["body"]["instructionIndex"].as_i64().unwrap();
    let text = ir["body"]["text"].as_str().unwrap();
    assert!(
        !text.is_empty() && text.contains(&format!("{idx}:")),
        "IR listing"
    );

    let ev = d.event("stopped");
    assert_eq!(ev["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 17);

    // Top frame reports its source file.
    d.send("stackTrace", json!({ "threadId": 1 }));
    let st = d.response("stackTrace");
    let path = st["body"]["stackFrames"][0]["source"]["path"]
        .as_str()
        .unwrap_or("");
    assert!(path.contains("demo.nu"), "frame source path: {path}");

    // Situational scopes (Pipeline / Registers / Process) are hidden when
    // empty; at this stop only Locals and Globals have content.
    d.send("scopes", json!({ "frameId": 0 }));
    let scopes = d.response("scopes");
    let names: Vec<String> = scopes["body"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["Locals", "Globals"]);

    // Locals: `return` (latest = classify "small"), plus files/total.
    let loc = d.locals();
    assert_eq!(loc.get("return").map(String::as_str), Some("\"small\""));
    assert!(loc.contains_key("files") && loc.contains_key("total"));
    let files = &loc["files"];
    assert!(files.contains("table 3 rows"), "files preview: {files}");

    // Visualize `files` -> full 3-record table.
    d.send("variables", json!({ "variablesReference": 1 }));
    let vars = d.response("variables");
    let files_ref = vars["body"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "files")
        .and_then(|v| v["variablesReference"].as_i64())
        .filter(|r| *r > 0)
        .expect("files expandable");
    d.send("nuDapVisualize", json!({ "variablesReference": files_ref }));
    let viz = d.response("nuDapVisualize");
    let rows = viz["body"]["value"].as_array().expect("array");
    assert_eq!(rows.len(), 3);
    assert!(rows[0].get("name").is_some() && rows[0].get("size").is_some());

    // Evaluate real expressions against captured variables.
    d.send(
        "evaluate",
        json!({ "expression": "$total + 100", "context": "repl" }),
    );
    assert_eq!(d.response("evaluate")["body"]["result"], "100");
    d.send(
        "evaluate",
        json!({ "expression": "$files | length", "context": "repl" }),
    );
    assert_eq!(d.response("evaluate")["body"]["result"], "3");

    // Clear the bp (it fires once per loop iteration) so continue terminates.
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

#[test]
#[deps(NU)]
fn custom_command_frame_and_parameters() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[5]); // inside `classify`

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    d.send("stackTrace", json!({ "threadId": 1 }));
    let frames = d.response("stackTrace");
    let frames = frames["body"]["stackFrames"].as_array().unwrap();
    assert_eq!(frames[0]["name"], "classify");
    assert_eq!(frames[0]["line"], 5);
    assert_eq!(frames[1]["line"], 16, "caller at the call site");

    // Parameter captured from the call site, and usable in evaluate.
    assert_eq!(d.locals().get("size").map(String::as_str), Some("120"));
    d.send(
        "evaluate",
        json!({ "expression": "$size * 2", "context": "watch" }),
    );
    assert_eq!(d.response("evaluate")["body"]["result"], "240");
}

#[test]
#[deps(NU)]
fn watch_expressions_can_call_the_scripts_own_commands() {
    // The scratch engine is cloned off the run engine *after* the parse, so the
    // script's own `def`s are in scope. A freshly built engine had only the
    // builtins, and this was "command not found".
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[17]); // inside the loop, `$f` bound

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    d.send(
        "evaluate",
        json!({ "expression": "classify 4096", "context": "watch" }),
    );
    assert_eq!(d.response("evaluate")["body"]["result"], "\"big\"");

    // And with a value taken from the paused frame.
    d.send(
        "evaluate",
        json!({ "expression": "classify $f.size", "context": "watch" }),
    );
    assert_eq!(d.response("evaluate")["body"]["result"], "\"small\"");
}

/// The value of a parameter isn't moved out for its only read while debugging.
#[test]
#[deps(NU)]
fn closure_param_visible_after_its_only_read() {
    let script = example("closure.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[4]); // `$doubled`, after `$elt` was read
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.locals().get("elt").map(String::as_str), Some("10"));
}

#[test]
#[deps(NU)]
fn closure_params_and_in_are_visible() {
    // Reading the real Stack (nushell #18708) exposes a closure's own
    // parameter — impossible under the old IR shadow reconstruction, which
    // never saw the callee's bindings.
    let script = example("closure.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[3]); // `let doubled = $elt * 2`, first iteration

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    let loc = d.locals();
    assert_eq!(
        loc.get("elt").map(String::as_str),
        Some("10"),
        "closure param visible: {loc:?}"
    );
    assert_eq!(
        loc.get("in").map(String::as_str),
        Some("10"),
        "$in is the current element: {loc:?}"
    );
    // And it resolves in watch expressions through the scratch engine.
    d.send(
        "evaluate",
        json!({ "expression": "$elt + 5", "context": "watch" }),
    );
    assert_eq!(d.response("evaluate")["body"]["result"], "15");
}

#[test]
#[deps(NU)]
fn closure_rows_show_source_and_captures() {
    // A closure-valued local reads as the literal the user wrote, not
    // `<closure>`. The source text comes from the block's span, which only the
    // eval thread can resolve — so this also covers the snapshot plumbing that
    // carries it to the server thread.
    let script = example("closure_value.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[4]); // `print "done"`, both closures bound

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    let loc = d.locals();
    assert_eq!(
        loc.get("double").map(String::as_str),
        Some("{|x| $x * 2}"),
        "closure body in the row: {loc:?}"
    );
    // `$n` is closed over, and the count comes off the value itself.
    assert_eq!(
        loc.get("scaled").map(String::as_str),
        Some("{|x| $x * $n} +1 capture"),
        "captures counted: {loc:?}"
    );

    // The count is only a summary — expanding the closure shows the captured
    // value itself, named as it was in the enclosing scope.
    d.send("variables", json!({ "variablesReference": 1 }));
    let locals = d.response("variables");
    let scaled_ref = locals["body"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "scaled")
        .and_then(|v| v["variablesReference"].as_i64())
        .expect("scaled is expandable");
    assert!(scaled_ref > 0, "capturing closure has a reference");

    d.send("variables", json!({ "variablesReference": scaled_ref }));
    let captures = d.response("variables");
    let captures: Vec<(String, String)> = captures["body"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap().to_string(),
                v["value"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(captures, vec![("n".to_string(), "10".to_string())]);
}

#[test]
#[deps(NU)]
fn stepping_never_lands_on_line_one() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({ "stopOnEntry": true }), &[]);
    assert_eq!(d.event("stopped")["body"]["reason"], "entry");

    let mut lines = vec![d.top_line()];
    let mut terminated = false;
    for _ in 0..100 {
        d.send("next", json!({ "threadId": 1 }));
        d.response("next");
        let ev = d.stop_or_term();
        if ev["event"] == "terminated" {
            terminated = true;
            break;
        }
        lines.push(d.top_line());
    }
    assert!(terminated, "ran to termination");
    assert!(
        !lines.contains(&1) && !lines.contains(&0),
        "no line 1/0: {lines:?}"
    );
}

#[test]
#[deps(NU)]
fn exception_breakpoint_pauses_at_the_raising_line() {
    let err = example("err.nu");
    let mut d = Dap::spawn();
    d.start(&err, json!({}), &[]);

    let ev = d.event("stopped");
    assert_eq!(ev["body"]["reason"], "exception");
    // The event text shows up in narrow client UI, so it stays the one-line
    // message — the full report is fetched with `exceptionInfo` below.
    let text = ev["body"]["text"].as_str().unwrap();
    assert_eq!(text, "boom");
    assert_eq!(d.top_line(), 4);

    d.send("exceptionInfo", json!({ "threadId": 1 }));
    let info = d.response("exceptionInfo");
    // The dialog gets nushell's whole diagnostic — message, source snippet and
    // label spans — not just the error's Display line.
    let description = info["body"]["description"].as_str().unwrap();
    assert!(description.contains("boom"), "description: {description}");
    assert!(description.contains("err.nu"), "description: {description}");
    assert!(
        description.contains(r#"error make {msg: "boom"}"#),
        "description: {description}"
    );
    // The id is nushell's diagnostic code, not a scraped variant name.
    let id = info["body"]["exceptionId"].as_str().unwrap();
    assert!(id.starts_with("nu::"), "exceptionId: {id}");

    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

#[test]
#[deps(NU)]
fn breakpoint_in_sourced_file_hits() {
    let multi = example("multi.nu");
    let helper = example("helper.nu");
    let mut d = Dap::spawn();
    d.initialize();
    d.send("launch", json!({ "program": multi, "stopOnEntry": false }));
    d.response("launch");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": helper }, "breakpoints": [{ "line": 2 }] }),
    );
    d.response("setBreakpoints");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_frame_name(), "double");
    assert_eq!(d.locals().get("x").map(String::as_str), Some("21"));
}

#[test]
#[deps(NU)]
fn breakpoint_verification_snaps_to_next_line() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[13]); // blank line

    // The eval thread reconciles the bp after parse -> `breakpoint` event.
    let ev = d.recv_until(|m| m["type"] == "event" && m["event"] == "breakpoint");
    let bp = &ev.unwrap()["body"]["breakpoint"];
    assert_eq!(bp["verified"], true);
    assert_eq!(bp["line"], 14, "snapped 13 -> 14");
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 14);
}

#[test]
#[deps(NU)]
fn conditional_breakpoint_and_logpoint() {
    let demo = example("demo.nu");

    // Conditional: only pause when $total > 4000 (third loop pass).
    let mut d = Dap::spawn();
    d.initialize();
    d.send("launch", json!({ "program": demo, "stopOnEntry": false }));
    d.response("launch");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo },
                "breakpoints": [{ "line": 17, "condition": "$total > 4000" }] }),
    );
    d.response("setBreakpoints");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.locals().get("total").map(String::as_str), Some("4216"));

    // Logpoint: three interpolated messages, no pause.
    let mut d = Dap::spawn();
    d.initialize();
    d.send("launch", json!({ "program": demo, "stopOnEntry": false }));
    d.response("launch");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo },
                "breakpoints": [{ "line": 16, "logMessage": "file {$f.name} total {$total}" }] }),
    );
    d.response("setBreakpoints");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    let mut logs = Vec::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        if ev["body"]["category"] == "console" {
            let o = ev["body"]["output"].as_str().unwrap();
            if !o.starts_with("nu-dap ") {
                logs.push(o.trim().to_string());
            }
        }
    }
    assert_eq!(logs.len(), 3, "logs: {logs:?}");
    assert_eq!(logs[0], "file a.txt total 0");
    assert_eq!(logs[2], "file c.log total 4216");

    // Conditional logpoint: DAP allows `condition` and `logMessage` on the same
    // breakpoint, and VS Code offers both in one editor. The condition gates the
    // logging — still no pause.
    let mut d = Dap::spawn();
    d.initialize();
    d.send("launch", json!({ "program": demo, "stopOnEntry": false }));
    d.response("launch");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo },
                "breakpoints": [{ "line": 16,
                                  "condition": "$total > 4000",
                                  "logMessage": "late {$f.name} total {$total}" }] }),
    );
    d.response("setBreakpoints");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    let mut logs = Vec::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        if ev["body"]["category"] == "console" {
            let o = ev["body"]["output"].as_str().unwrap();
            if !o.starts_with("nu-dap ") {
                logs.push(o.trim().to_string());
            }
        }
    }
    assert_eq!(logs, vec!["late c.log total 4216".to_string()], "{logs:?}");

    // Logpoint written in nushell's own interpolation syntax (`$"...($x)"`)
    // instead of DAP `{expr}` — must interpolate the same way.
    let mut d = Dap::spawn();
    d.initialize();
    d.send("launch", json!({ "program": demo, "stopOnEntry": false }));
    d.response("launch");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo },
                "breakpoints": [{ "line": 16,
                    "logMessage": "$\"file ($f.name) total ($total)\"" }] }),
    );
    d.response("setBreakpoints");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    let mut nu_logs = Vec::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        if ev["body"]["category"] == "console" {
            let o = ev["body"]["output"].as_str().unwrap();
            if !o.starts_with("nu-dap ") {
                nu_logs.push(o.trim().to_string());
            }
        }
    }
    assert_eq!(nu_logs.len(), 3, "nu logs: {nu_logs:?}");
    assert_eq!(nu_logs[0], "file a.txt total 0");
    assert_eq!(nu_logs[2], "file c.log total 4216");
}

/// The `initialize` request carries the client's coordinate bases. The
/// adapter is 1-based inside, so a client that declares 0-based numbering must
/// have every line and column it sends *and* receives shifted — and since
/// columns now decide whether an inline breakpoint fires, getting this wrong
/// would misplace breakpoints, not just markers.
#[test]
#[deps(NU)]
fn a_zero_based_client_gets_zero_based_coordinates() {
    let pipeline = example("pipeline.nu");
    let mut d = Dap::spawn();

    d.send(
        "initialize",
        json!({
            "adapterID": "nushell",
            "linesStartAt1": false,
            "columnsStartAt1": false,
        }),
    );
    d.response("initialize");
    d.event("initialized");

    d.send(
        "launch",
        json!({ "program": pipeline, "stopOnEntry": true }),
    );
    d.response("launch");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    d.event("stopped");

    // Line 4 of the file is line 3 to this client, and the statement in
    // column 1 is column 0.
    d.send(
        "breakpointLocations",
        json!({ "source": { "path": pipeline }, "line": 3 }),
    );
    let body = d.response("breakpointLocations");
    let locs = body["body"]["breakpoints"].as_array().unwrap();
    assert!(!locs.is_empty(), "line 3 (0-based) is line 4 of the file");
    assert_eq!(locs[0]["line"], 3, "lines come back 0-based");
    assert_eq!(locs[0]["column"], 0, "columns come back 0-based");

    // The closure body, as this client numbers it.
    let column = locs
        .last()
        .and_then(|b| b["column"].as_i64())
        .expect("a position");

    d.send(
        "setBreakpoints",
        json!({
            "source": { "path": pipeline },
            "breakpoints": [{ "line": 3, "column": column }],
        }),
    );
    let set = d.response("setBreakpoints");
    let bp = &set["body"]["breakpoints"][0];
    assert_eq!(bp["verified"], true);
    assert_eq!(bp["line"], 3, "echoed back in the client's numbering");
    assert_eq!(bp["column"], column);

    // It binds where the 1-based client's equivalent breakpoint binds: inside
    // the closure, so two frames deep.
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "stopped");
    d.send("stackTrace", json!({ "threadId": 1 }));
    let f = d.response("stackTrace");
    let frames = f["body"]["stackFrames"].as_array().unwrap();
    assert_eq!(frames.len(), 2, "inside the closure");
    assert_eq!(frames[0]["line"], 3, "stack frames are 0-based too");
    assert_eq!(frames[0]["column"], column);
}

/// `breakpointLocations` reports every position on a line that can carry a
/// breakpoint, so the client can snap an inline breakpoint onto a real
/// instruction instead of guessing a column.
#[test]
#[deps(NU)]
fn breakpoint_locations_lists_every_position_on_a_line() {
    let pipeline = example("pipeline.nu");
    let mut d = Dap::spawn();
    // stopOnEntry, so the parse is done and the positions are known.
    d.initialize();
    d.send(
        "launch",
        json!({ "program": pipeline, "stopOnEntry": true }),
    );
    d.response("launch");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    d.event("stopped");

    d.send(
        "breakpointLocations",
        json!({ "source": { "path": pipeline }, "line": 4 }),
    );
    let body = d.response("breakpointLocations");
    let locs = body["body"]["breakpoints"].as_array().unwrap();

    let cols: Vec<i64> = locs
        .iter()
        .map(|b| {
            assert_eq!(b["line"], 4);
            b["column"].as_i64().expect("column")
        })
        .collect();

    // `let doubled = ($nums | each {|n| $n * 2 })` compiles to several
    // positions: the statement itself through to the closure body.
    assert!(
        cols.len() > 2,
        "a line with a pipeline and a closure should offer several positions: {cols:?}"
    );
    assert_eq!(cols.first(), Some(&1), "the statement itself: {cols:?}");
    assert!(
        cols.windows(2).all(|w| w[0] < w[1]),
        "positions should be sorted and deduped: {cols:?}"
    );

    // A line with nothing on it offers nothing.
    d.send(
        "breakpointLocations",
        json!({ "source": { "path": pipeline }, "line": 1 }),
    );
    let body = d.response("breakpointLocations");
    assert_eq!(body["body"]["breakpoints"].as_array().unwrap().len(), 0);
}

/// The point of inline breakpoints: one line holding both a pipeline stage
/// and a closure body can be broken on separately.
///
/// A gutter breakpoint covers the whole line, so it fires at the stage *and*
/// once per element inside the closure. An inline breakpoint bound to the
/// closure's own column fires only there.
#[test]
#[deps(NU)]
fn inline_breakpoint_targets_one_position_on_a_shared_line() {
    let pipeline = example("pipeline.nu");

    /// Depth of every stop until termination, at most `cap` of them.
    fn stop_depths(d: &mut Dap, cap: usize) -> Vec<usize> {
        let mut depths = Vec::new();
        for _ in 0..cap {
            if d.stop_or_term()["event"] != "stopped" {
                break;
            }
            d.send("stackTrace", json!({ "threadId": 1 }));
            let f = d.response("stackTrace");
            depths.push(f["body"]["stackFrames"].as_array().unwrap().len());
            d.cont();
        }
        depths
    }

    // A gutter breakpoint on line 4: the pipeline stage (one frame) then the
    // closure body once per element (two frames).
    let mut d = Dap::spawn();
    d.start(&pipeline, json!({}), &[4]);
    assert_eq!(
        stop_depths(&mut d, 6),
        vec![1, 2, 2, 2],
        "a gutter breakpoint should cover the stage and every iteration"
    );
    drop(d);

    // The same line, bound to the closure body's column: iterations only.
    let mut d = Dap::spawn();
    d.initialize();
    d.send(
        "launch",
        json!({ "program": pipeline, "stopOnEntry": true }),
    );
    d.response("launch");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    d.event("stopped");

    d.send(
        "breakpointLocations",
        json!({ "source": { "path": pipeline }, "line": 4 }),
    );
    let body = d.response("breakpointLocations");
    // The last position on the line is inside the closure body.
    let column = body["body"]["breakpoints"]
        .as_array()
        .unwrap()
        .last()
        .and_then(|b| b["column"].as_i64())
        .expect("a position on line 4");

    d.send(
        "setBreakpoints",
        json!({
            "source": { "path": pipeline },
            "breakpoints": [{ "line": 4, "column": column }],
        }),
    );
    let set = d.response("setBreakpoints");
    let bp = &set["body"]["breakpoints"][0];
    assert_eq!(bp["verified"], true);
    assert_eq!(bp["line"], 4);
    // The bound column comes back, so the client can place the marker.
    assert_eq!(bp["column"], column);

    d.cont();
    assert_eq!(
        stop_depths(&mut d, 6),
        vec![2, 2, 2],
        "an inline breakpoint in the closure should skip the pipeline stage"
    );
}

#[test]
#[deps(NU)]
fn step_into_pipeline_stage_shows_input() {
    let pipeline = example("pipeline.nu");
    let mut d = Dap::spawn();
    d.start(&pipeline, json!({}), &[4]); // `$nums | each {|n| $n * 2}`
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");

    // Clear the bp so the next stop is attributable to the step.
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": pipeline }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");

    // F11 stops at the `each` call with `in → each` = the list.
    d.send("stepIn", json!({ "threadId": 1 }));
    d.response("stepIn");
    assert_eq!(d.stop_or_term()["event"], "stopped");
    let pipe = d.variables(2); // Pipeline scope
    assert_eq!(pipe.get("in → each").map(String::as_str), Some("[1, 2, 3]"));

    // F11 again descends into the same-line closure (one frame deeper).
    d.send("stepIn", json!({ "threadId": 1 }));
    d.response("stepIn");
    assert_eq!(d.stop_or_term()["event"], "stopped");
    d.send("stackTrace", json!({ "threadId": 1 }));
    let frames = d.response("stackTrace");
    assert!(frames["body"]["stackFrames"].as_array().unwrap().len() >= 2);
    assert_eq!(frames["body"]["stackFrames"][0]["line"], 4);
}

#[test]
#[deps(NU)]
fn globals_scope_exposes_nu_and_env() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[17]);
    d.event("stopped");

    d.send("variables", json!({ "variablesReference": 6 })); // Globals
    let g = d.response("variables");
    let g = g["body"]["variables"].as_array().unwrap();
    let nu_ref = g
        .iter()
        .find(|v| v["name"] == "$nu")
        .and_then(|v| v["variablesReference"].as_i64())
        .filter(|r| *r > 0)
        .expect("$nu expandable");
    assert!(g.iter().any(|v| v["name"] == "$env"));
    let nu = d.variables(nu_ref);
    assert!(
        ["pid", "os-info", "temp-path", "home-path", "config-path"]
            .iter()
            .any(|k| nu.contains_key(*k)),
        "$nu fields: {:?}",
        nu.keys().collect::<Vec<_>>()
    );
}

#[test]
#[deps(NU)]
fn time_travel_step_back_through_history() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[17]);
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 17);
    assert!(d.locals().contains_key("total"), "total live");

    // Step Back through recorded history: earlier lines, earlier state, and
    // never resumes (no terminated).
    let mut saw_earlier_line = false;
    let mut saw_before_total = false;
    for _ in 0..15 {
        d.send("stepBack", json!({ "threadId": 1 }));
        d.response("stepBack");
        let ev = d.stop_or_term();
        assert_eq!(ev["event"], "stopped", "stepBack never resumes");
        if d.top_line() < 17 {
            saw_earlier_line = true;
        }
        if !d.locals().contains_key("total") {
            saw_before_total = true;
        }
    }
    assert!(saw_earlier_line, "stepped back to earlier lines");
    assert!(saw_before_total, "reached a point before `total` existed");

    // Reverse-continue: no earlier breakpoint recorded, so it lands at the
    // first recorded moment and stays paused (never resumes execution).
    d.send("reverseContinue", json!({ "threadId": 1 }));
    d.response("reverseContinue");
    assert_eq!(
        d.stop_or_term()["event"],
        "stopped",
        "reverseContinue stays paused"
    );

    // Continue from the past returns to the live frontier (line 17), then a
    // live continue after clearing the bp runs to termination.
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "stopped");
    assert_eq!(d.top_line(), 17);
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

#[test]
#[deps(NU)]
fn lazy_top_level_pipeline_breakpoints_hit() {
    let script = example("lazy_iter.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[6]); // inside `each { print … }`

    let mut ins = Vec::new();
    for _ in 0..3 {
        let ev = d.stop_or_term();
        if ev["event"] != "stopped" {
            break;
        }
        assert_eq!(d.top_line(), 6);
        ins.push(d.locals().get("in").cloned().unwrap_or_default());
        d.cont();
    }
    assert_eq!(ins, ["10", "20", "30"], "element visible as $in each pass");
}

#[test]
#[deps(NU, TESTBIN_ECHO_ENV_STDERR_FAIL)]
fn failing_external_attaches_stderr(playground: Playground) -> nu_test_support::Result {
    let script = playground.path().join("nu_dap_extfail.nu");
    let testbin = TESTBIN_ECHO_ENV_STDERR_FAIL
        .path()
        .to_string_lossy()
        .to_string();
    let testbin = serde_json::to_string(&testbin).unwrap();

    std::fs::write(
        &script,
        format!(
            "print \"start\"\n$env.FOO = \"AADSTS-detail\"\nlet testbin = {testbin}\n^$testbin FOO\nprint \"unreachable\"\n"
        ),
    )?;
    let script = script.to_string_lossy().into_owned();

    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);
    let ev = d.event("stopped");
    assert_eq!(ev["body"]["reason"], "exception");
    let text = ev["body"]["text"].as_str().unwrap();
    assert!(text.to_lowercase().contains("non-zero exit"));
    assert!(text.contains("AADSTS-detail"), "stderr attached: {text}");

    // Process scope (ref 5) exposes the stderr tail.
    d.send("variables", json!({ "variablesReference": 5 }));
    let proc = d.response("variables");
    assert!(
        proc["body"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "last error output")
    );

    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
    Ok(())
}

#[test]
#[deps(NU)]
fn entry_point_runs_a_chosen_function() {
    let lib = example("lib.nu");

    // Chosen entry point with args + breakpoint inside.
    let mut d = Dap::spawn();
    d.start(
        &lib,
        json!({ "entryPoint": "greet", "args": ["world"] }),
        &[4],
    );
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_frame_name(), "greet");
    assert_eq!(
        d.locals().get("name").map(String::as_str),
        Some("\"world\"")
    );
    d.cont();
    let mut out = String::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(out.contains("hello world"), "entry ran: {out}");

    // Unknown entry point errors clearly.
    let mut d = Dap::spawn();
    d.start(&lib, json!({ "entryPoint": "nope" }), &[]);
    let mut err = String::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        if ev["body"]["category"] == "stderr" {
            err.push_str(ev["body"]["output"].as_str().unwrap_or(""));
        }
    }
    assert!(err.contains("entry point `nope`"), "clear error: {err}");

    // No entry point and no `main`: run top-level only, terminate cleanly.
    let mut d = Dap::spawn();
    d.start(&lib, json!({}), &[]);
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

#[test]
#[deps(NU)]
fn main_receives_args_and_flags() {
    let script = example("main_args.nu");
    let mut d = Dap::spawn();
    d.start(
        &script,
        json!({ "args": ["bob", "7", "--verbose", "--tag", "prod"] }),
        &[2],
    );
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    let loc = d.locals();
    assert_eq!(loc.get("verbose").map(String::as_str), Some("true"));
    assert_eq!(loc.get("tag").map(String::as_str), Some("\"prod\""));

    // Launching a required-arg main with none is a friendly error, not a dump.
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);
    let mut err = String::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        if ev["body"]["category"] == "stderr" {
            err.push_str(ev["body"]["output"].as_str().unwrap_or(""));
        }
    }
    assert!(
        err.contains("requires the argument `name`"),
        "friendly: {err}"
    );
    assert!(!err.contains("GenericError"), "no debug dump: {err}");
}

#[test]
#[deps(NU)]
fn deep_variables_hydrate_on_demand() {
    let deep = example("deep.nu");
    let mut d = Dap::spawn();
    d.start(&deep, json!({}), &[4]);
    d.event("stopped");

    let loc = d.locals();
    let uni = &loc["uni"];
    assert!(
        uni.contains("(130 chars)") && uni.contains('…'),
        "unicode-safe: {uni}"
    );

    // Walk `deep` six levels down to the leaf — past the eager horizon, so
    // this exercises on-demand hydration.
    d.send("variables", json!({ "variablesReference": 1 }));
    let vars = d.response("variables");
    let mut reference = vars["body"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "deep")
        .and_then(|v| v["variablesReference"].as_i64())
        .expect("deep expandable");
    let mut leaf = None;
    for _ in 0..7 {
        d.send("variables", json!({ "variablesReference": reference }));
        let r = d.response("variables");
        let child = r["body"]["variables"][0].clone();
        match child["variablesReference"].as_i64() {
            Some(next) if next > 0 => reference = next,
            _ => {
                leaf = child["value"].as_str().map(str::to_string);
                break;
            }
        }
    }
    assert_eq!(leaf.as_deref(), Some("\"bottom\""), "hydrated to depth 6");
}

/// The debugger shadows `print` with its own shim, so the shim's flags have to
/// match upstream's: a missing one turns a script that runs fine under `nu`
/// into a parse error under `nu --dap`. `--raw` was the one that got away.
#[test]
#[deps(NU)]
fn print_accepts_the_same_flags_as_upstream() -> nu_test_support::Result {
    let script = example("print_flags.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);

    let mut out = String::new();
    loop {
        let ev = d
            .recv_until(|m| {
                m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
            })
            .expect("output or terminated");
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }

    // A missing flag would surface as a parse error instead of the text.
    assert!(!out.contains("parse error"), "out: {out}");
    for expected in ["plain", "raw text", "short raw", "no newline"] {
        assert!(out.contains(expected), "missing {expected:?} in: {out}");
    }
    // `--raw` on binary writes the bytes themselves, not a hex row.
    assert!(out.contains("hi"), "raw binary not written through: {out}");
    assert!(!out.contains("0x[68 69]"), "binary was formatted: {out}");
    Ok(())
}

/// `--raw` on a byte stream (here `open --raw` on non-UTF-8 bytes) has to
/// write the bytes themselves, as upstream `print --raw` does, rather than the
/// decimal rendering of each binary chunk.
#[test]
#[deps(NU)]
fn print_raw_byte_stream(playground: Playground) -> nu_test_support::Result {
    let bin = playground.path().join("raw_bytes.bin");
    let script = playground.path().join("raw_bytes.nu");
    std::fs::write(&bin, [0xff, b'h', b'i'])?;
    std::fs::write(&script, "open --raw raw_bytes.bin | print --raw\n")?;

    let mut d = Dap::spawn();
    d.start(&script.to_string_lossy(), json!({}), &[]);

    let out = d.output_until_terminated();
    assert!(out.contains("hi"), "raw bytes not written through: {out}");
    assert!(
        !out.contains("[255, 104, 105]"),
        "binary was formatted: {out}"
    );
    Ok(())
}

/// `--raw` on a text byte stream ends an unfinished last line unless `-n` is
/// passed, matching upstream `print`.
#[test]
#[deps(NU)]
fn print_raw_text_byte_stream_ends_unfinished_line(
    playground: Playground,
) -> nu_test_support::Result {
    let script = playground.path().join("raw_text_stream.nu");
    std::fs::write(
        &script,
        "[a b] | str join | print --raw\nprint next\n[c d] | str join | print --raw -n\nprint same\n",
    )?;

    let mut d = Dap::spawn();
    d.start(&script.to_string_lossy(), json!({}), &[]);

    let out = d.output_until_terminated();
    assert!(out.ends_with("ab\nnext\ncdsame\n"), "out: {out:?}");
    Ok(())
}

#[test]
#[deps(NU, TESTBIN_INPUT_BYTES_LENGTH)]
fn external_command_gets_empty_stdin() -> nu_test_support::Result {
    let script = example("external_stdin.nu");
    let mut d = Dap::spawn_with_env(
        "NUSHELL_TEST_INPUT_BYTES_LENGTH",
        TESTBIN_INPUT_BYTES_LENGTH.path(),
    );
    d.start(&script, json!({}), &[]);
    // Reaching `terminated` (rather than the watchdog killing a hung process)
    // is itself the "external got EOF, didn't block" assertion.
    let mut out = String::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(
        out.contains("before")
            && out.lines().any(|line| line.trim() == "0")
            && out.contains("after"),
        "out: {out}"
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn debuggee_receives_converted_path_without_config(
    playground: Playground,
) -> nu_test_support::Result {
    let script = playground.path().join("path.nu");
    std::fs::write(
        &script,
        "$env.PATH | describe --detailed | get type | print\n",
    )?;
    let mut dap = Dap::spawn_with_env("PATH", playground.path().join("keep"));
    dap.start(&script.to_string_lossy(), json!({}), &[]);
    let output = dap.output_until_terminated();
    assert!(output.lines().any(|line| line.trim() == "list"), "{output}");
    Ok(())
}

#[test]
#[deps(NU)]
fn startup_config_reaches_the_debuggee(playground: Playground) -> nu_test_support::Result {
    // The adapter evaluates the user's startup files before serving, so a
    // debugged script sees the same shell the user has: custom commands and
    // `$env` from config.nu, not a bare engine. An external there writes to
    // stderr: with no newline after it, its output would otherwise run into
    // the first DAP header and no reply could be read.
    let config = playground.path().join("config.nu");
    std::fs::write(
        &config,
        "^$nu.current-exe -n --no-std-lib -c \"print --no-newline config-external\"\n\
         def dap-config-helper [] { \"helper-ran\" }\n$env.DAP_FROM_CONFIG = \"env-ok\"\n",
    )?;

    let script = playground.path().join("uses_config.nu");
    std::fs::write(
        &script,
        "print (dap-config-helper)\nprint $env.DAP_FROM_CONFIG\n",
    )?;

    let mut d = Dap::spawn_with_args(["--config", &config.to_string_lossy()]);
    d.start(&script.to_string_lossy(), json!({}), &[]);

    let mut out = String::new();
    loop {
        let ev = d
            .recv_until(|m| {
                m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
            })
            .expect("output or terminated");
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(out.contains("helper-ran"), "config.nu command: {out}");
    assert!(out.contains("env-ok"), "config.nu env var: {out}");
    Ok(())
}

#[test]
#[deps(NU)]
fn launch_cwd_survives_an_overlay_command_in_a_config_block(
    playground: Playground,
) -> nu_test_support::Result {
    // The overlay stays on the stack that ran the startup files, but the debuggee runs on a new
    // one, so the launch `cwd` must not be shadowed by the `PWD` that `overlay use` left in it.
    let config = playground.path().join("config.nu");
    std::fs::write(
        &config,
        "module spam { export-env { $env.X = 1 } }\nif true { overlay use spam }\n",
    )?;
    let env_config = playground.path().join("env.nu");
    std::fs::write(&env_config, "")?;

    let project = playground.path().join("project");
    std::fs::create_dir(&project)?;
    std::fs::write(
        project.join("helper.nu"),
        "export def foo [] { \"from-helper\" }\n",
    )?;
    let script = project.join("uses_helper.nu");
    std::fs::write(&script, "use ./helper.nu foo\nprint (foo)\n")?;

    let mut d = Dap::spawn_with_args([
        "--config",
        &config.to_string_lossy(),
        "--env-config",
        &env_config.to_string_lossy(),
    ]);
    d.start(
        &script.to_string_lossy(),
        json!({ "cwd": project.to_string_lossy() }),
        &[],
    );

    let out = d.output_until_terminated();
    assert!(out.contains("from-helper"), "out: {out}");
    Ok(())
}

#[test]
#[deps(NU)]
fn hot_restart_reruns_in_the_same_session() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[14]); // `mut total = 0` — hit once per run

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 14);

    d.send("restart", json!({}));
    d.response("restart");
    // A fresh run re-hits the breakpoint with NO terminated event in between.
    let ev = d.stop_or_term();
    assert_eq!(ev["event"], "stopped");
    assert_eq!(ev["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 14);

    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

/// A restart is one DAP session, so the client never replays its
/// configuration: the id counter and the exception filter have to survive it.
/// They used to reset, which reissued ids the carried-over breakpoints still
/// held and silently switched pausing-on-errors back on.
#[test]
#[deps(NU)]
fn restart_keeps_breakpoint_ids_unique_and_the_exception_filter() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[14]);

    // Turn pausing on errors off before restarting.
    d.send("setExceptionBreakpoints", json!({ "filters": [] }));
    d.response("setExceptionBreakpoints");

    let first_id = {
        d.send(
            "setBreakpoints",
            json!({
                "source": { "path": demo },
                "breakpoints": [{ "line": 14 }],
            }),
        );
        let resp = d.response("setBreakpoints");
        resp["body"]["breakpoints"][0]["id"].as_i64().expect("id")
    };

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");

    d.send("restart", json!({}));
    d.response("restart");
    let ev = d.stop_or_term();
    assert_eq!(ev["event"], "stopped");

    // A breakpoint set after the restart must not reuse an id that the
    // carried-over breakpoints are still using.
    d.send(
        "setBreakpoints",
        json!({
            "source": { "path": example("multi.nu") },
            "breakpoints": [{ "line": 1 }],
        }),
    );
    let resp = d.response("setBreakpoints");
    let new_id = resp["body"]["breakpoints"][0]["id"].as_i64().expect("id");
    assert!(
        new_id > first_id,
        "id {new_id} was already issued before the restart (first was {first_id})"
    );

    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

#[test]
#[deps(NU)]
fn last_line_breakpoint_does_not_refire() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[22]); // `print $summary` — the last statement

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 22);
    // Continue must terminate, not re-stop on a stray line-1 "arrival".
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

#[test]
#[deps(NU)]
fn builtin_pipe_stage_walk_and_env_mutation() {
    let pipeline = example("pipeline.nu");
    let mut d = Dap::spawn();
    d.start(&pipeline, json!({}), &[10]); // after `$env.NU_DAP_TEST = ...` (line 8)
    d.event("stopped");

    // Runtime `$env.X = …` mutation is visible in Globals -> $env.
    d.send("variables", json!({ "variablesReference": 6 }));
    let g = d.response("variables");
    let env_ref = g["body"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "$env")
        .and_then(|v| v["variablesReference"].as_i64())
        .expect("$env expandable");
    let env = d.variables(env_ref);
    assert_eq!(
        env.get("NU_DAP_TEST").map(String::as_str),
        Some("\"hello-env\"")
    );

    // Walk the all-builtin pipeline stage by stage: F11 stops at each call
    // with `in → <cmd>` showing the value flowing in.
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": pipeline }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    let mut stages = Vec::new();
    for _ in 0..3 {
        d.send("stepIn", json!({ "threadId": 1 }));
        d.response("stepIn");
        if d.stop_or_term()["event"] != "stopped" {
            break;
        }
        let pipe = d.variables(2);
        if let Some((k, v)) = pipe.iter().find(|(k, _)| k.starts_with("in → ")) {
            stages.push((k.clone(), v.clone()));
        }
    }
    assert_eq!(
        stages,
        vec![
            ("in → split row".to_string(), "\"a-b\"".to_string()),
            ("in → get".to_string(), "\"<list stream>\"".to_string()),
            ("in → str upcase".to_string(), "\"a\"".to_string()),
        ]
    );
}

#[test]
#[deps(NU)]
fn leaf_values_visualize_by_container_and_name() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[28]); // blob / payload / markup in scope
    d.event("stopped");

    // Binary leaf: inline hex preview, and nuDapVisualize -> a hex marker.
    let loc = d.locals();
    let blob = &loc["blob"];
    assert!(
        blob.starts_with("0x[de ad be ef") && blob.contains("(24 bytes)"),
        "blob: {blob}"
    );
    d.send(
        "nuDapVisualize",
        json!({ "containerReference": 1, "name": "blob" }),
    );
    let viz = d.response("nuDapVisualize");
    assert_eq!(viz["body"]["value"]["length"], 24);
    assert_eq!(
        viz["body"]["value"]["$nuBinary"],
        "deadbeefcafebabe00112233445566778899aabbccddeeff"
    );

    // String leaf: nuDapVisualize returns the full string.
    d.send(
        "nuDapVisualize",
        json!({ "containerReference": 1, "name": "payload" }),
    );
    let viz = d.response("nuDapVisualize");
    let s = viz["body"]["value"].as_str().unwrap();
    assert!(s.starts_with('{') && s.contains("\"user\""), "payload: {s}");
}

#[test]
#[deps(NU)]
fn time_travel_reaches_pipe_stages_and_survives_a_tiny_buffer() {
    let demo = example("demo.nu");

    // Pipe-stage granularity going back: break after `$files | length`
    // (line 22) and Step Back until a Pipeline `in → cmd` is exposed.
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[22]);
    d.event("stopped");
    let mut saw_pipe_stage = false;
    for _ in 0..20 {
        d.send("stepBack", json!({ "threadId": 1 }));
        d.response("stepBack");
        if d.stop_or_term()["event"] != "stopped" {
            break;
        }
        if d.variables(2).keys().any(|k| k.starts_with("in → ")) {
            saw_pipe_stage = true;
            break;
        }
    }
    assert!(
        saw_pipe_stage,
        "Step Back lands on a pipe stage with `in → cmd`"
    );
    drop(d);

    // A tiny ring buffer must not crash; stepBack still works and the run
    // still finishes.
    let mut d = Dap::spawn();
    d.start(&demo, json!({ "timeTravelMaxSteps": 2 }), &[17]);
    d.event("stopped");
    for _ in 0..5 {
        d.send("stepBack", json!({ "threadId": 1 }));
        d.response("stepBack");
        d.recv_until(|m| m["type"] == "event" && m["event"] == "stopped");
    }
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    // May land back at the frontier once before terminating.
    let ev = d.stop_or_term();
    if ev["event"] == "stopped" {
        d.cont();
        assert_eq!(d.stop_or_term()["event"], "terminated");
    } else {
        assert_eq!(ev["event"], "terminated");
    }
}

#[test]
#[deps(NU)]
fn interactive_input_becomes_a_prompt() {
    let dir = std::env::temp_dir();
    let script = dir.join("nu_dap_input.nu");
    std::fs::write(
        &script,
        "let x = ([alpha beta gamma] | input list \"pick\")\nprint $\"picked:($x)\"\n",
    )
    .unwrap();
    let script = script.to_string_lossy().into_owned();

    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);
    let ui = d.event("nuDapUi");
    assert_eq!(ui["body"]["kind"], "list");
    assert_eq!(ui["body"]["items"][1], "beta");
    let id = ui["body"]["id"].clone();
    d.send("nuDapUiReply", json!({ "id": id, "index": 1 }));

    let mut out = String::new();
    loop {
        let ev = d.recv_until(|m| {
            m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
        });
        let ev = ev.unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(out.contains("picked:beta"), "answer reached script: {out}");
    let _ = std::fs::remove_file(&script);
}

#[test]
#[deps(NU)]
fn input_box_returns_typed_text_and_listen_is_unsupported() {
    let dir = std::env::temp_dir();

    // `input` -> an input box whose answer flows back into the script.
    let box_script = dir.join("nu_dap_inputbox.nu");
    std::fs::write(
        &box_script,
        "let n = (input \"name?\")\nprint $\"hi:($n)\"\n",
    )
    .unwrap();
    let box_script = box_script.to_string_lossy().into_owned();
    let mut d = Dap::spawn();
    d.start(&box_script, json!({}), &[]);
    let ui = d.event("nuDapUi");
    assert_eq!(ui["body"]["kind"], "text");
    d.send(
        "nuDapUiReply",
        json!({ "id": ui["body"]["id"].clone(), "value": "world" }),
    );
    let mut out = String::new();
    loop {
        let ev = d
            .recv_until(|m| {
                m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
            })
            .unwrap();
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(out.contains("hi:world"), "input box answer: {out}");
    let _ = std::fs::remove_file(&box_script);

    // `input listen` (raw key events) has no VS Code equivalent -> clean error.
    let listen_script = dir.join("nu_dap_listen.nu");
    std::fs::write(&listen_script, "input listen\n").unwrap();
    let listen_script = listen_script.to_string_lossy().into_owned();
    let mut d = Dap::spawn();
    d.start(&listen_script, json!({}), &[]);
    let ev = d.event("stopped");
    assert_eq!(ev["body"]["reason"], "exception");
    assert!(
        ev["body"]["text"]
            .as_str()
            .unwrap()
            .contains("`input listen` is not supported"),
        "listen error: {}",
        ev["body"]["text"]
    );
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
    let _ = std::fs::remove_file(&listen_script);
}

/// Two requested breakpoints that snap to the same steppable line: the first
/// wins, the second is reported unverified (never silently dropped, and never
/// overwriting the winner).
#[test]
#[deps(NU)]
fn breakpoints_colliding_on_one_line_report_the_loser() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[21]);
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");

    // Line 20 is blank, so it snaps forward onto 21 — which the second
    // requested breakpoint asks for directly. Parsing is done by now, so the
    // collision is resolved in the setBreakpoints response itself.
    d.send(
        "setBreakpoints",
        json!({
            "source": { "path": demo },
            "breakpoints": [{ "line": 20 }, { "line": 21 }],
        }),
    );
    let resp = d.response("setBreakpoints");
    let bps = resp["body"]["breakpoints"].as_array().expect("breakpoints");
    assert_eq!(bps.len(), 2, "one entry per requested breakpoint: {resp}");
    assert_eq!(bps[0]["verified"], true);
    assert_eq!(bps[0]["line"], 21, "snapped forward off the blank line");
    assert_eq!(bps[1]["verified"], false, "loser is not verified: {resp}");
    assert_eq!(bps[1]["line"], 21, "reported where it was requested");
    assert!(
        bps[1]["message"].as_str().unwrap_or("").contains("21"),
        "loser explains itself: {resp}"
    );
    assert_ne!(bps[0]["id"], bps[1]["id"], "distinct ids");

    d.send(
        "setBreakpoints",
        json!({ "source": { "path": demo }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

// --------------------------------------------------------------------------
// Review follow-ups (PR #18738)
// --------------------------------------------------------------------------

/// `generate_nu_constant()` runs long before the `--dap` branch, so setting
/// the flag there left `$nu.is-dap` false.
#[test]
#[deps(NU)]
fn dap_mode_is_visible_to_the_debuggee_and_is_not_interactive() {
    let script = example("nu_flags.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);
    let out = d.output_until_terminated();
    assert!(
        out.contains("is-dap=true is-interactive=false"),
        "unexpected flags: {out}"
    );
}

/// `pause` and `stopOnEntry` shared a run mode, so a user pause was announced
/// as `"entry"`.
#[test]
#[deps(NU)]
fn a_user_pause_is_reported_as_a_pause() {
    let script = example("long_loop.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);

    d.send("pause", json!({ "threadId": 1 }));
    d.response("pause");
    assert_eq!(d.event("stopped")["body"]["reason"], "pause");
}

/// `stopOnEntry` keeps its own reason.
#[test]
#[deps(NU)]
fn stop_on_entry_is_still_reported_as_entry() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({ "stopOnEntry": true }), &[]);
    assert_eq!(d.event("stopped")["body"]["reason"], "entry");
}

/// Breakpoints set before `launch` used to be dropped silently, and the run
/// never started: state was created by `launch`, the eval thread only by
/// `configurationDone`.
#[test]
#[deps(NU)]
fn breakpoints_survive_a_launch_that_arrives_last() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start_configure_first(&demo, &[14]);

    let bps = d.last_set_breakpoints["body"]["breakpoints"]
        .as_array()
        .expect("a breakpoint per request")
        .clone();
    assert_eq!(bps.len(), 1, "breakpoint accepted before launch: {bps:?}");
    assert_eq!(bps[0]["verified"], true);
    assert_eq!(bps[0]["line"], 14);

    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(d.top_line(), 14);
}

/// Restarting a *running* script; the other restart tests only cover one
/// parked at a breakpoint, where the outgoing run exits immediately.
#[test]
#[deps(NU)]
fn restarting_mid_run_leaves_exactly_one_run() {
    let script = example("long_loop.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({}), &[]);

    // Past the adapter's banner and into the script's own output.
    d.recv_until(|m| {
        m["event"] == "output"
            && m["body"]["output"]
                .as_str()
                .is_some_and(|o| o.contains("tick"))
    })
    .expect("the script started");
    d.send("restart", json!({}));
    d.response("restart");

    let out = d.output_until_terminated();
    let ticks: Vec<i64> = out
        .lines()
        .filter_map(|l| l.trim().strip_prefix("tick "))
        .filter_map(|n| n.parse().ok())
        .collect();

    // From the replacement's first tick on, the numbers climb 1..=20 with no
    // second run cutting in.
    let restarted = ticks
        .iter()
        .rposition(|&n| n == 1)
        .expect("the replacement run started from the top");
    assert_eq!(
        ticks[restarted..],
        (1..=20).collect::<Vec<_>>()[..],
        "interleaved runs: {ticks:?}"
    );
    assert!(
        out.contains("done"),
        "the replacement ran to the end: {out}"
    );
}

/// A `restart` between `launch` and `configurationDone` used to spawn a run,
/// and then `configurationDone` spawned a second one on the same state.
#[test]
#[deps(NU)]
fn restart_before_the_run_starts_is_refused() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.initialize();
    d.send("launch", json!({ "program": demo, "stopOnEntry": true }));
    d.response("launch");

    d.send("restart", json!({}));
    let resp = d.response("restart");
    assert_eq!(resp["success"], false, "{resp}");

    d.send("configurationDone", json!({}));
    d.response("configurationDone");
    assert_eq!(d.event("stopped")["body"]["reason"], "entry");
    d.cont();
    // One run, so one terminated event, and no second `stopped`.
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

/// The scratch engine inherited the DAP prompt shims, which block until the
/// client's reply is dispatched — by the thread `evaluate` ran on.
#[test]
#[deps(NU)]
fn evaluating_a_prompt_errors_instead_of_hanging() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[14]);
    d.event("stopped");

    d.send(
        "evaluate",
        json!({ "expression": "input \"name\"", "context": "repl" }),
    );
    let resp = d.response("evaluate");
    assert_eq!(resp["success"], false, "{resp}");
    let msg = resp["message"].as_str().unwrap_or("");
    assert!(msg.contains("`input` is not supported here"), "{msg}");
}

/// `evaluate` runs off the thread that reads stdin, and is bounded.
#[test]
#[deps(NU)]
fn a_slow_evaluate_neither_blocks_the_loop_nor_hangs() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[14]);
    d.event("stopped");

    d.send("evaluate", json!({ "expression": "sleep 30sec" }));
    d.send("threads", json!({}));

    // Must come back while the expression is still running.
    let first = d
        .recv_until(|m| m["type"] == "response")
        .expect("a response");
    assert_eq!(
        first["command"], "threads",
        "the dispatch loop blocked on evaluate: {first}"
    );

    let resp = d.response("evaluate");
    assert_eq!(resp["success"], false, "{resp}");
    let msg = resp["message"].as_str().unwrap_or("");
    assert!(msg.contains("did not finish within"), "{msg}");
}

/// A list in the launch args is a list for `main`, as it is for `nu script.nu`.
#[test]
#[deps(NU)]
fn main_receives_a_list() {
    let mut d = Dap::spawn();
    d.start(
        &example("main_list.nu"),
        json!({ "args": ["--hosts", "[web1, web2]"] }),
        &[],
    );
    let mut out = String::new();
    loop {
        let event = d
            .recv_until(|m| {
                m["type"] == "event" && (m["event"] == "output" || m["event"] == "terminated")
            })
            .unwrap();
        if event["event"] == "terminated" {
            break;
        }
        out.push_str(event["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(out.contains("web1+web2"), "{out}");
}

/// `main` is called through a source nu-dap synthesizes, `<entry-call>`, which
/// no client can open. stopOnEntry stops on the first line of `main`, the
/// synthetic frame is a label with no source, and stepping out of `main` never
/// stops in it.
#[test]
#[deps(NU)]
fn stop_on_entry_in_a_main_script_stops_in_main() {
    let script = example("main_args.nu");
    let mut d = Dap::spawn();
    d.start(
        &script,
        json!({ "stopOnEntry": true, "args": ["bob", "7"] }),
        &[],
    );
    assert_eq!(d.event("stopped")["body"]["reason"], "entry");

    d.send("stackTrace", json!({ "threadId": 1 }));
    let frames = d.response("stackTrace")["body"]["stackFrames"].clone();
    let frames = frames.as_array().unwrap();
    assert_eq!(frames[0]["name"], "main", "{frames:?}");
    assert_eq!(frames[0]["line"], 2, "{frames:?}");
    assert!(
        frames[0]["source"]["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("main_args.nu")),
        "{frames:?}"
    );
    let entry = frames.last().unwrap();
    assert!(entry["source"].is_null(), "{entry}");
    assert_eq!(entry["presentationHint"], "label", "{entry}");
    assert!(
        entry["name"].as_str().unwrap().starts_with("main bob 7"),
        "{entry}"
    );

    d.send("stepOut", json!({ "threadId": 1 }));
    d.response("stepOut");
    assert_eq!(d.stop_or_term()["event"], "terminated");
}

/// With top-level code before `main`, the synthetic frame must not borrow the
/// position of the last top-level line that ran.
#[test]
#[deps(NU)]
fn entry_call_frame_has_no_source_after_top_level_code(
    playground: Playground,
) -> nu_test_support::Result {
    playground.file(
        "top_then_main.nu",
        "print top\ndef main [name: string] {\n    print $name\n}\n",
    )?;
    let script = playground.path().join("top_then_main.nu");

    let mut d = Dap::spawn();
    d.start(&script.to_string_lossy(), json!({ "args": ["bob"] }), &[3]);
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");

    d.send("stackTrace", json!({ "threadId": 1 }));
    let frames = d.response("stackTrace")["body"]["stackFrames"].clone();
    let frames = frames.as_array().unwrap();
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!(frames[0]["line"], 3, "{frames:?}");
    assert!(frames[1]["source"].is_null(), "{frames:?}");
    assert_eq!(frames[1]["presentationHint"], "label", "{frames:?}");
    assert_eq!(frames[1]["name"], "main bob", "{frames:?}");
    Ok(())
}

/// Run Without Debugging: no stop on entry, at a breakpoint or on an error,
/// even with the exception filter on, and the output still arrives.
#[test]
#[deps(NU)]
fn no_debug_runs_straight_through(playground: Playground) -> nu_test_support::Result {
    playground.file(
        "no_debug.nu",
        "print start\ntry { error make { msg: caught } }\nprint end\n",
    )?;
    let script = playground.path().join("no_debug.nu");
    let script = script.to_string_lossy();

    let mut d = Dap::spawn();
    d.initialize();
    d.send(
        "launch",
        json!({ "program": script, "noDebug": true, "stopOnEntry": true }),
    );
    d.response("launch");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": script }, "breakpoints": [{ "line": 3 }] }),
    );
    d.response("setBreakpoints");
    d.send("setExceptionBreakpoints", json!({ "filters": ["error"] }));
    d.response("setExceptionBreakpoints");
    d.send("configurationDone", json!({}));
    d.response("configurationDone");

    let mut out = String::new();
    loop {
        let ev = d
            .recv_until(|m| {
                m["type"] == "event"
                    && (m["event"] == "output"
                        || m["event"] == "stopped"
                        || m["event"] == "terminated")
            })
            .expect("output, stopped or terminated");
        assert_ne!(ev["event"], "stopped", "noDebug run stopped: {ev}");
        if ev["event"] == "terminated" {
            break;
        }
        out.push_str(ev["body"]["output"].as_str().unwrap_or(""));
    }
    assert!(out.contains("start") && out.contains("end"), "{out}");
    Ok(())
}

/// Stop still stops a run without the debugger: nothing reads the terminate
/// request at an instruction, so it raises the run's interrupt signal itself.
#[test]
#[deps(NU)]
fn no_debug_run_stops_on_terminate() {
    let script = example("long_loop.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({ "noDebug": true }), &[]);
    d.recv_until(|m| {
        m["event"] == "output"
            && m["body"]["output"]
                .as_str()
                .is_some_and(|out| out.contains("tick 1"))
    })
    .expect("first tick");

    d.send("terminate", json!({}));
    d.response("terminate");
    let out = d.output_until_terminated();
    assert!(!out.contains("done"), "ran to the end: {out}");
}

/// `restart` carries the re-resolved launch configuration, so an edit to
/// launch.json applies. A later restart without one keeps the new arguments,
/// and a configuration that can't be used leaves the run alone.
#[test]
#[deps(NU)]
fn restart_uses_the_launch_arguments_it_carries() {
    let script = example("main_args.nu");
    let mut d = Dap::spawn();
    d.start(&script, json!({ "args": ["bob", "1"] }), &[2]);
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");

    d.send(
        "restart",
        json!({ "arguments": { "args": ["no-program"] } }),
    );
    assert_eq!(d.response("restart")["success"], false);

    d.send(
        "restart",
        json!({ "arguments": { "program": script, "args": ["carol", "2"] } }),
    );
    assert_eq!(d.response("restart")["success"], true);
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    assert_eq!(
        d.locals().get("name").map(String::as_str),
        Some("\"carol\"")
    );

    d.send("restart", json!({}));
    d.response("restart");
    assert_eq!(d.event("stopped")["body"]["reason"], "breakpoint");
    d.send(
        "setBreakpoints",
        json!({ "source": { "path": script }, "breakpoints": [] }),
    );
    d.response("setBreakpoints");
    d.cont();
    let out = d.output_until_terminated();
    assert!(out.contains("carol:2") && !out.contains("bob"), "{out}");
}

/// An empty `cwd` is no cwd: the run starts in the script's directory.
#[test]
#[deps(NU)]
fn empty_cwd_means_the_script_directory(playground: Playground) -> nu_test_support::Result {
    playground.file("pwd.nu", "print $env.PWD\n")?;
    let script = playground.path().join("pwd.nu");

    let mut d = Dap::spawn();
    d.start(&script.to_string_lossy(), json!({ "cwd": "" }), &[]);
    let out = d.output_until_terminated();
    let dir_name = playground.path().file_name().unwrap().to_string_lossy();
    assert!(out.trim().ends_with(&*dir_name), "PWD: {out:?}");
    Ok(())
}

/// Each time-travel stop answers its request first, then sends the IR panel
/// that stop's position, then `stopped`, the order of a live stop.
#[test]
#[deps(NU)]
fn time_travel_stops_answer_first_then_send_their_ir() {
    let demo = example("demo.nu");
    let mut d = Dap::spawn();
    d.start(&demo, json!({}), &[17]);
    let live = d.event("nuDapIr");
    d.event("stopped");
    d.pending.clear();

    let mut positions = vec![live["body"]["instructionIndex"].clone()];
    for command in ["stepBack", "reverseContinue", "next"] {
        d.send(command, json!({ "threadId": 1 }));
        let mut order = Vec::new();
        loop {
            let m = d.read_one().expect("a message");
            if m["type"] == "response" {
                order.push(format!("response {}", m["command"]));
            } else if m["event"] == "nuDapIr" {
                order.push("nuDapIr".to_string());
                positions.push(m["body"]["instructionIndex"].clone());
            } else if m["event"] == "stopped" {
                order.push("stopped".to_string());
                break;
            }
        }
        assert_eq!(
            order,
            [
                format!("response \"{command}\""),
                "nuDapIr".into(),
                "stopped".into()
            ],
            "{command}"
        );
    }
    // The panel moved with the stops instead of keeping the live position.
    assert!(
        positions.iter().any(|p| *p != positions[0]),
        "{positions:?}"
    );
}

/// Cancelling an `input` prompt is Ctrl+C at a terminal prompt: `input` raises
/// an error the script can catch, instead of returning nothing.
#[test]
#[deps(NU)]
fn cancelling_an_input_prompt_interrupts_it(playground: Playground) -> nu_test_support::Result {
    playground.file(
        "cancel.nu",
        "try { input \"name?\"; print answered } catch { print cancelled }\n",
    )?;
    let script = playground.path().join("cancel.nu");

    let mut d = Dap::spawn();
    d.start(&script.to_string_lossy(), json!({}), &[]);
    let ui = d.event("nuDapUi");
    d.send(
        "nuDapUiReply",
        json!({ "id": ui["body"]["id"].clone(), "cancelled": true }),
    );
    // The exception filter is on by default, so the error pauses first.
    assert_eq!(d.event("stopped")["body"]["reason"], "exception");
    d.cont();
    let out = d.output_until_terminated();
    assert!(
        out.contains("cancelled") && !out.contains("answered"),
        "{out}"
    );
    Ok(())
}
