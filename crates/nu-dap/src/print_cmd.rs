//! A `print` command for the embedded engine.
//!
//! Nushell's real `print` lives in nu-cli, so an engine built from the
//! library crates alone parses `print foo` as an *external* command, which
//! fails to spawn and can't even coerce a record argument to argv.
//!
//! Ours renders through the `table` command as nu's does, but writes to the
//! DAP client as `output` events: process stdout belongs to the protocol.

use crate::dap::protocol::DapWriter;
use crate::dap::types::DapEvent;
use crate::state::DebugState;
use nu_engine::{command_prelude::*, eval_ir_call};
use nu_protocol::{
    ir,
    shell_error::{self, generic::GenericError, io::IoError},
};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct DapPrint {
    pub writer: DapWriter,
}

/// How one `print` invocation renders: its flags plus the DAP `output`
/// category they resolved to.
#[derive(Clone, Copy)]
struct PrintOpts<'a> {
    no_newline: bool,
    /// `--raw`: no table pass, and binary goes out as its own bytes.
    raw: bool,
    category: &'a str,
}

impl Command for DapPrint {
    fn name(&self) -> &str {
        "print"
    }

    fn description(&self) -> &str {
        "Print the given values to the debug console."
    }

    fn signature(&self) -> Signature {
        Signature::build("print")
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (Type::Any, Type::Nothing),
            ])
            .allow_variants_without_examples(true)
            .rest("rest", SyntaxShape::Any, "The values to print.")
            .switch(
                "no-newline",
                "print without inserting a newline for the line ending",
                Some('n'),
            )
            .switch("stderr", "print to stderr instead of stdout", Some('e'))
            .switch(
                "raw",
                "print without formatting (including binary data)",
                Some('r'),
            )
            .category(Category::Strings)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args: Vec<Value> = call.rest(engine_state, stack, 0)?;
        let no_newline = call.has_flag(engine_state, stack, "no-newline")?;
        let to_stderr = call.has_flag(engine_state, stack, "stderr")?;
        let opts = PrintOpts {
            no_newline,
            raw: call.has_flag(engine_state, stack, "raw")?,
            category: if to_stderr { "stderr" } else { "stdout" },
        };

        if args.is_empty() {
            if !matches!(input, PipelineData::Empty) {
                self.emit(engine_state, stack, call, input, opts)?;
            }
        } else {
            for arg in args {
                self.emit(engine_state, stack, call, arg.into_pipeline_data(), opts)?;
            }
        }
        Ok(PipelineData::empty())
    }
}

// Prompts have no terminal under the debugger (stdin is NUL), but there is a
// UI on the wire: `input`/`input list` emit a `nuDapUi` event, the extension
// answers with `nuDapUiReply`, and the eval thread blocks in between.

const UI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Block until the client answers UI request `id` (or cancel/terminate).
fn wait_ui_reply(
    state: &DebugState,
    id: u64,
    span: nu_protocol::Span,
) -> Result<crate::state::UiReply, ShellError> {
    let deadline = nu_utils::time::Instant::now() + UI_TIMEOUT;
    let mut replies = state.ui.replies.lock();
    loop {
        if let Some(reply) = replies.remove(&id) {
            return Ok(reply);
        }
        if state
            .terminate_flag
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ShellError::Generic(GenericError::new(
                "debug session is terminating".to_string(),
                "prompt abandoned".to_string(),
                span,
            )));
        }
        if nu_utils::time::Instant::now() >= deadline {
            return Err(ShellError::Generic(GenericError::new(
                "no answer from the debugger UI".to_string(),
                "the prompt dialog timed out".to_string(),
                span,
            )));
        }
        state
            .ui
            .cv
            .wait_for(&mut replies, std::time::Duration::from_millis(500));
    }
}

/// Render one `input list` choice as the line the user reads in the picker.
///
/// Strings pass through bare, matching upstream `input list`: `[apple banana]
/// | input list` must read `apple`, not the Variables row's quoted `"apple"`.
/// Everything else borrows [`crate::variables::short_render`], the only
/// renderer that keeps a container to one bounded line. See
/// `docs/value-rendering.md`.
fn pick_label(value: &Value, ctx: crate::variables::RenderCtx<'_>) -> String {
    match value {
        Value::String { val, .. } => val.clone(),
        other => crate::variables::short_render(other, ctx),
    }
}

/// `input [prompt]` → VS Code input box.
#[derive(Clone)]
pub(crate) struct DapInput {
    pub state: Arc<DebugState>,
    pub writer: DapWriter,
}

impl std::fmt::Debug for DapInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DapInput")
    }
}

impl Command for DapInput {
    fn name(&self) -> &str {
        "input"
    }

    fn description(&self) -> &str {
        "Prompt for text via the debugger UI (input box)."
    }

    fn signature(&self) -> Signature {
        Signature::build("input")
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .allow_variants_without_examples(true)
            .optional("prompt", SyntaxShape::String, "Prompt to show.")
            .named(
                "default",
                SyntaxShape::String,
                "default value if nothing is entered",
                Some('d'),
            )
            .switch("suppress-output", "ignored under the debugger", Some('s'))
            .category(Category::Platform)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let prompt: Option<String> = call.opt(engine_state, stack, 0)?;
        let default: Option<String> = call.get_flag(engine_state, stack, "default")?;
        let id = self
            .state
            .ui
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        self.writer.event(DapEvent::NuDapUi {
            id,
            kind: "text",
            prompt: prompt.unwrap_or_else(|| "Input".into()),
            default,
            items: None,
            multi: None,
            truncated: None,
        });

        let reply = wait_ui_reply(&self.state, id, call.head)?;
        if reply.cancelled {
            // The error `input` raises for Ctrl+C in a terminal, so the
            // script stops, or a `try` around the prompt takes over.
            return Err(IoError::new(
                shell_error::io::ErrorKind::from_std(std::io::ErrorKind::Interrupted),
                call.head,
                None,
            )
            .into());
        }
        Ok(Value::string(reply.value.unwrap_or_default(), call.head).into_pipeline_data())
    }
}

/// `input list [prompt] --multi --index --fuzzy` → VS Code quick pick.
#[derive(Clone)]
pub(crate) struct DapInputList {
    pub state: Arc<DebugState>,
    pub writer: DapWriter,
}

impl std::fmt::Debug for DapInputList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DapInputList")
    }
}

impl Command for DapInputList {
    fn name(&self) -> &str {
        "input list"
    }

    fn description(&self) -> &str {
        "Pick from a list via the debugger UI (quick pick)."
    }

    fn signature(&self) -> Signature {
        Signature::build("input list")
            .input_output_types(vec![(Type::Any, Type::Any)])
            .allow_variants_without_examples(true)
            .optional("prompt", SyntaxShape::String, "Prompt to show.")
            .switch("multi", "allow multiple selections", Some('m'))
            .switch("index", "return the index instead of the item", Some('i'))
            .switch(
                "fuzzy",
                "ignored (the quick pick filters natively)",
                Some('f'),
            )
            .category(Category::Platform)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let prompt: Option<String> = call.opt(engine_state, stack, 0)?;
        let multi = call.has_flag(engine_state, stack, "multi")?;
        let as_index = call.has_flag(engine_state, stack, "index")?;

        let items: Vec<Value> = match input.into_value(call.head)? {
            Value::List { vals, .. } => vals.to_vec(),
            Value::Nothing { .. } => Vec::new(),
            single => vec![single],
        };
        if items.is_empty() {
            return Err(ShellError::Generic(GenericError::new(
                "no options to choose from".to_string(),
                "`input list` received an empty list".to_string(),
                call.head,
            )));
        }
        const MAX_ITEMS: usize = 1000;
        let config = engine_state.get_config();
        let cache = self.state.cache.lock().clone();
        let ctx = crate::variables::RenderCtx {
            config,
            cache: &cache,
        };
        let labels: Vec<String> = items
            .iter()
            .take(MAX_ITEMS)
            .map(|v| pick_label(v, ctx))
            .collect();

        let id = self
            .state
            .ui
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        self.writer.event(DapEvent::NuDapUi {
            id,
            kind: "list",
            prompt: prompt.unwrap_or_else(|| "Select an item".into()),
            default: None,
            items: Some(labels),
            multi: Some(multi),
            truncated: Some(items.len() > MAX_ITEMS),
        });

        let reply = wait_ui_reply(&self.state, id, call.head)?;
        if reply.cancelled {
            return Ok(Value::nothing(call.head).into_pipeline_data());
        }

        let value = if multi {
            let picked = reply.indices.unwrap_or_default();
            if as_index {
                Value::list(
                    picked
                        .iter()
                        .map(|&i| Value::int(i as i64, call.head))
                        .collect(),
                    call.head,
                )
            } else {
                Value::list(
                    picked
                        .iter()
                        .filter_map(|&i| items.get(i).cloned())
                        .collect(),
                    call.head,
                )
            }
        } else {
            let i = reply.index.unwrap_or(0);
            if as_index {
                Value::int(i as i64, call.head)
            } else {
                items.get(i).cloned().unwrap_or(Value::nothing(call.head))
            }
        };
        Ok(value.into_pipeline_data())
    }
}

/// A prompt command replaced by an error: it either needs a terminal, or has
/// no UI to prompt with (the scratch engine — see [`crate::eval_scratch`]).
#[derive(Clone, Debug)]
pub(crate) struct DapInputUnsupported {
    pub name: &'static str,
    pub reason: &'static str,
    pub help: &'static str,
}

impl Command for DapInputUnsupported {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "Not available under the debugger."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name)
            .input_output_types(vec![(Type::Any, Type::Any)])
            .allow_variants_without_examples(true)
            .rest("rest", SyntaxShape::Any, "Ignored.")
            .category(Category::Platform)
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Err(ShellError::Generic(
            GenericError::new(
                format!("`{}` is not supported here", self.name),
                self.reason.to_string(),
                call.head,
            )
            .with_help(self.help),
        ))
    }
}

impl DapPrint {
    /// Render data like nu's `print` (through `table` when registered) and
    /// forward the text to the DAP client.
    fn emit(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        data: PipelineData,
        opts: PrintOpts<'_>,
    ) -> Result<(), ShellError> {
        // `--raw`, as upstream: no table pass, and binary is its own bytes
        // rather than a hex dump. The DAP wire carries text, so the bytes are
        // decoded lossily on the way out.
        if opts.raw {
            if let PipelineData::Value(Value::Binary { val: bytes, .. }, _) = &data {
                self.writer
                    .output(opts.category, String::from_utf8_lossy(bytes).into_owned());
                return Ok(());
            }
            // Mirror upstream `PipelineData::print_raw` by streaming `ByteStream`
            // directly through `write_to` (carrying incomplete UTF-8 tails across
            // chunk boundaries) rather than falling through to decimal array formatting.
            if let PipelineData::ByteStream(stream, ..) = data {
                let mut writer = DapLossyWriter {
                    writer: &self.writer,
                    category: opts.category,
                    pending: Vec::new(),
                };
                // Flush any trailing incomplete UTF-8 even if the stream errors mid-way.
                let result = stream.write_to(&mut writer);
                writer.finish();
                return result;
            }
            return self.emit_values(engine_state, data, opts);
        }

        let data = match engine_state.table_decl_id {
            Some(decl_id) => {
                let table_call = ir::Call::build(decl_id, call.head);
                eval_ir_call(engine_state, stack, table_call, data)?
            }
            None => data,
        };

        self.emit_values(engine_state, data, opts)
    }

    /// Render each value in `data` and send it as an `output` event.
    fn emit_values(
        &self,
        engine_state: &EngineState,
        data: PipelineData,
        opts: PrintOpts<'_>,
    ) -> Result<(), ShellError> {
        let config = engine_state.get_config();
        for value in data {
            let mut out = match value {
                Value::Error { error, .. } => return Err(*error),
                v => v.to_expanded_string("\n", config),
            };
            if !opts.no_newline {
                out.push('\n');
            }
            self.writer.output(opts.category, out);
        }
        Ok(())
    }
}

/// `std::io::Write` adapter that forwards streamed bytes to DAP `output` events
/// as lossy UTF-8 while holding back incomplete trailing multi-byte sequences
/// across chunk boundaries.
struct DapLossyWriter<'a> {
    writer: &'a DapWriter,
    category: &'a str,
    pending: Vec<u8>,
}

impl DapLossyWriter<'_> {
    fn finish(mut self) {
        if !self.pending.is_empty() {
            self.writer.output(
                self.category,
                String::from_utf8_lossy(&self.pending).into_owned(),
            );
            self.pending.clear();
        }
    }
}

impl std::io::Write for DapLossyWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.pending.extend_from_slice(buf);
        let emitted = drain_complete_utf8(&mut self.pending);
        if !emitted.is_empty() {
            self.writer.output(self.category, emitted);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Decode complete UTF-8 (and malformed interior bytes as U+FFFD) from `buf`,
/// leaving any trailing incomplete multi-byte UTF-8 sequence in `buf`.
fn drain_complete_utf8(buf: &mut Vec<u8>) -> String {
    let mut out = String::new();
    let mut consumed = 0;
    loop {
        match std::str::from_utf8(&buf[consumed..]) {
            Ok(valid) => {
                out.push_str(valid);
                consumed = buf.len();
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    out.push_str(
                        std::str::from_utf8(&buf[consumed..consumed + valid_len])
                            .expect("valid_up_to guarantees valid UTF-8"),
                    );
                    consumed += valid_len;
                }
                match err.error_len() {
                    Some(bad_len) => {
                        out.push('\u{FFFD}');
                        consumed += bad_len;
                    }
                    None => break, // incomplete UTF-8 tail at end of chunk: hold back
                }
            }
        }
    }
    if consumed > 0 {
        buf.drain(..consumed);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{DapLossyWriter, drain_complete_utf8};
    use crate::dap::protocol::DapWriter;
    use nu_protocol::{ByteStream, ByteStreamType, ShellError, Signals, Span};
    use std::io::{self, Read, Write};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Clone, Default)]
    struct SharedSink(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("sink lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Parse all DAP `output` event bodies emitted to `sink`.
    fn output_events(sink: &SharedSink) -> Vec<String> {
        let bytes = sink.0.lock().expect("sink lock").clone();
        let text = String::from_utf8(bytes).expect("DAP wire frames are UTF-8");
        let mut bodies = Vec::new();
        let mut rest = text.as_str();
        while let Some(sep) = rest.find("\r\n\r\n") {
            let header = &rest[..sep];
            let len: usize = header
                .strip_prefix("Content-Length: ")
                .expect("Content-Length header")
                .trim()
                .parse()
                .expect("numeric Content-Length");
            let body_start = sep + 4;
            let body = &rest[body_start..body_start + len];
            let json: serde_json::Value = serde_json::from_str(body).expect("valid DAP JSON");
            if json.get("event").and_then(|v| v.as_str()) == Some("output") {
                bodies.push(
                    json["body"]["output"]
                        .as_str()
                        .expect("output string")
                        .to_string(),
                );
            }
            rest = &rest[body_start + len..];
        }
        bodies
    }

    struct SplitThenErrorReader {
        sent_first: bool,
    }

    impl Read for SplitThenErrorReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.sent_first {
                self.sent_first = true;
                let chunk = b"ok \xf0\x9f";
                buf[..chunk.len()].copy_from_slice(chunk);
                Ok(chunk.len())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "stream failed mid-character",
                ))
            }
        }
    }

    struct SplitThenInterruptReader {
        sent_first: bool,
        interrupt: Arc<AtomicBool>,
    }

    impl Read for SplitThenInterruptReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.sent_first {
                self.sent_first = true;
                self.interrupt.store(true, Ordering::SeqCst);
                let chunk = b"part \xf0\x9f";
                buf[..chunk.len()].copy_from_slice(chunk);
                Ok(chunk.len())
            } else {
                Ok(0)
            }
        }
    }

    #[test]
    fn drain_complete_utf8_preserves_split_multibyte_and_replaces_invalid() {
        // Split 4-byte emoji (🦀 = F0 9F A6 80) across two chunks.
        let mut buf = b"hi \xf0\x9f".to_vec();
        assert_eq!(drain_complete_utf8(&mut buf), "hi ");
        assert_eq!(buf, b"\xf0\x9f");

        buf.extend_from_slice(b"\xa6\x80!\xffok\xe2\x82");
        assert_eq!(drain_complete_utf8(&mut buf), "🦀!\u{FFFD}ok");
        assert_eq!(buf, b"\xe2\x82");
    }

    #[test]
    fn raw_byte_stream_flushes_split_tail_and_propagates_io_error() {
        let sink = SharedSink::default();
        let dap_writer = DapWriter::new(Box::new(sink.clone()));
        let stream = ByteStream::read(
            SplitThenErrorReader { sent_first: false },
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::Binary,
        );

        let mut writer = DapLossyWriter {
            writer: &dap_writer,
            category: "stdout",
            pending: Vec::new(),
        };
        let result = stream.write_to(&mut writer);
        writer.finish();

        assert!(result.is_err(), "I/O error must propagate to caller");
        assert_eq!(output_events(&sink), vec!["ok ", "\u{FFFD}"]);
    }

    #[test]
    fn raw_byte_stream_flushes_split_tail_and_propagates_interrupt() {
        let sink = SharedSink::default();
        let dap_writer = DapWriter::new(Box::new(sink.clone()));
        let interrupt = Arc::new(AtomicBool::new(false));
        let signals = Signals::new(interrupt.clone());
        let stream = ByteStream::read(
            SplitThenInterruptReader {
                sent_first: false,
                interrupt,
            },
            Span::test_data(),
            signals,
            ByteStreamType::Binary,
        );

        let mut writer = DapLossyWriter {
            writer: &dap_writer,
            category: "stdout",
            pending: Vec::new(),
        };
        let result = stream.write_to(&mut writer);
        writer.finish();

        assert!(
            matches!(result, Err(ShellError::Interrupted { .. })),
            "expected Interrupted error, got {result:?}"
        );
        assert_eq!(output_events(&sink), vec!["part ", "\u{FFFD}"]);
    }
}
