//! Stores the result of an interactive pipeline in `$ans.last`.
//!
//! Values are stored right away. Streams pass through a tee that copies them, up to the
//! `max_last_result_size` budget, while they are displayed.

use nu_protocol::{
    ByteStream, ByteStreamSource, ByteStreamType, ListStream, PipelineData, PipelineMetadata,
    Reader, Signals, Span, Value, ValueIterator,
    ast::Block,
    block_is_bare_last_result_with,
    engine::{EngineState, LastResultSink, LastResultTruncation, Stack},
    truncate_list_item, truncate_value_to_budget, value_from_bytes, value_is_error_only,
};
use std::io::Read;

/// Store the successful interactive pipeline result as last-result when appropriate.
///
/// Skips bare last-result retrievals. Values are stored right away. Streams are wrapped in a tee
/// that keeps them lazy, so they reach display as they are produced and `$ans.last` is stored
/// once they end.
pub(crate) fn maybe_store_last_result(
    engine_state: &EngineState,
    stack: &mut Stack,
    block: &Block,
    pipeline_data: PipelineData,
) -> PipelineData {
    let budget = stack.get_config(engine_state).max_last_result_size_bytes();

    // Bare `$ans` / `$ans.*` cell-paths (rename via LAST_RESULT_VAR_NAME) must not re-store `.last`.
    let mut get_block = |id| engine_state.get_block(id).as_ref();
    if block_is_bare_last_result_with(block, &mut get_block) {
        return pipeline_data;
    }

    if budget == 0 {
        // Budget 0: drop `.last`; snapshot still sets exit_code/duration/command.
        stack.clear_last_result_payload();
        return pipeline_data;
    }

    match pipeline_data {
        PipelineData::Empty => {
            stack.set_last_result(Value::nothing(Span::unknown()), None, budget);
            PipelineData::Empty
        }
        PipelineData::Value(value, metadata) => {
            if !value_is_error_only(&value) {
                stack.set_last_result(value.clone(), metadata.clone(), budget);
            }
            PipelineData::Value(value, metadata)
        }
        PipelineData::ListStream(stream, metadata) => tee_list_stream(
            stack,
            stream,
            metadata,
            budget,
            engine_state.signals().clone(),
        ),
        PipelineData::ByteStream(stream, metadata) => tee_byte_stream(
            stack,
            stream,
            metadata,
            budget,
            engine_state.signals().clone(),
        ),
    }
}

/// The part of a stream tee that stores its copy in `$ans.last`.
///
/// The copy is stored when the tee is dropped, however the stream ended: `$ans.last` is what passed
/// through, flagged as truncated if it went over budget or some was left unread (a display hook
/// that stops early, an error, Ctrl-C). If nothing was read at all, the previous `$ans.last` stays.
///
/// The previous `$ans.last` stays readable while the stream runs, so its lazy closures can still
/// use it, until it and the copy no longer fit in the budget together. It is freed then, so the
/// two never hold more than the budget between them.
struct StreamCapture {
    sink: LastResultSink,
    metadata: Option<PipelineMetadata>,
    signals: Signals,
    span: Span,
    budget: usize,
    /// [`Value::memory_size`] of the previous `$ans.last`, or `0` once it is freed.
    previous_size: usize,
    /// Part of the stream did not fit in the copy.
    overflowed: bool,
    /// The source ran out, so nothing was left unread.
    exhausted: bool,
}

impl StreamCapture {
    fn new(
        stack: &Stack,
        metadata: Option<PipelineMetadata>,
        signals: Signals,
        span: Span,
        budget: usize,
    ) -> Self {
        Self {
            sink: stack.last_result_sink(),
            metadata,
            signals,
            span,
            budget,
            previous_size: stack.last_result_memory_size(),
            overflowed: false,
            exhausted: false,
        }
    }

    /// The source has no more to give. An interrupted source says the same, but it wasn't done.
    fn source_ended(&mut self) {
        self.exhausted |= !self.signals.interrupted();
    }

    /// Call before the copy grows to `size`: frees the previous `$ans.last` if both wouldn't fit.
    fn make_room(&mut self, size: usize) {
        if self.previous_size > 0 && self.previous_size.saturating_add(size) > self.budget {
            self.sink.clear_payload();
            self.previous_size = 0;
        }
    }

    /// Whether a tee with an empty copy read nothing at all, rather than an empty stream.
    fn nothing_read(&self, copy_is_empty: bool) -> bool {
        copy_is_empty && !self.overflowed && !self.exhausted
    }

    /// Store `copy` as `$ans.last`, flagged with why it is less than the whole stream, if it is.
    ///
    /// Going over budget wins when both apply, since raising the limit is what the user can act on.
    fn store(&mut self, copy: Value) {
        let (stored, cut) = truncate_value_to_budget(copy, self.budget);
        if value_is_error_only(&stored) {
            return;
        }
        let truncation = if self.overflowed || cut {
            Some(LastResultTruncation::OverBudget)
        } else if self.exhausted {
            None
        } else {
            Some(LastResultTruncation::UnfinishedStream)
        };
        self.sink.store(stored, self.metadata.take(), truncation);
    }
}

/// Copies a list stream into `$ans.last` as its items pass through to the consumer.
///
/// Items are pulled only when the consumer asks for them, so capture never holds up display. See
/// [`StreamCapture`] for what gets stored and when.
struct ListStreamTee {
    iter: ValueIterator,
    capture: StreamCapture,
    kept: Vec<Value>,
    /// [`Value::memory_size`] of a list holding `kept`.
    used: usize,
}

impl ListStreamTee {
    /// Keep a copy of `item` if it fits. The first that doesn't ends the copy, the same way it ends
    /// a list cut down by [`truncate_value_to_budget`].
    fn copy_item(&mut self, item: &Value) {
        if self.capture.overflowed {
            return;
        }

        let budget = self.capture.budget;
        let used = self.used.saturating_add(item.memory_size());
        if used <= budget {
            self.capture.make_room(used);
            self.used = used;
            self.kept.push(item.clone());
        } else {
            self.capture.overflowed = true;
            self.capture.make_room(budget);
            let remaining = budget.saturating_sub(self.used);
            self.kept.extend(truncate_list_item(item, remaining));
        }
    }
}

impl Iterator for ListStreamTee {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        let item = self.iter.next();
        match &item {
            Some(item) => self.copy_item(item),
            None => self.capture.source_ended(),
        }
        item
    }
}

impl Drop for ListStreamTee {
    fn drop(&mut self) {
        if !self.capture.nothing_read(self.kept.is_empty()) {
            let copy = Value::list(std::mem::take(&mut self.kept), self.capture.span);
            self.capture.store(copy);
        }
    }
}

/// Wrap a list stream in a [`ListStreamTee`].
fn tee_list_stream(
    stack: &Stack,
    stream: ListStream,
    metadata: Option<PipelineMetadata>,
    budget: usize,
    signals: Signals,
) -> PipelineData {
    let span = stream.span();
    let capture = StreamCapture::new(stack, metadata.clone(), signals, span, budget);
    let stream = stream.modify(|iter| ListStreamTee {
        iter,
        capture,
        kept: Vec::new(),
        used: Value::list(vec![], span).memory_size(),
    });
    PipelineData::ListStream(stream, metadata)
}

/// Copies a byte stream into `$ans.last` as its bytes pass through to the consumer.
///
/// See [`StreamCapture`] for what gets stored and when.
struct ByteStreamTee {
    reader: Reader,
    capture: StreamCapture,
    type_: ByteStreamType,
    trim_trailing_newline: bool,
    preformatted: bool,
    /// How much of the budget can hold bytes, once the value that wraps them is paid for.
    max_bytes: usize,
    prefix: Vec<u8>,
}

impl ByteStreamTee {
    fn new(
        reader: Reader,
        capture: StreamCapture,
        type_: ByteStreamType,
        trim_trailing_newline: bool,
    ) -> Self {
        Self {
            reader,
            type_,
            trim_trailing_newline,
            preformatted: false,
            max_bytes: capture.budget.saturating_sub(std::mem::size_of::<Value>()),
            capture,
            prefix: Vec::new(),
        }
    }

    /// Append to `prefix`, growing it like [`Vec`] does but never past `max_bytes`.
    fn copy_bytes(&mut self, bytes: &[u8]) {
        let needed = self.prefix.len() + bytes.len();
        if needed > self.prefix.capacity() {
            let capacity = needed.max(self.prefix.capacity() * 2).min(self.max_bytes);
            self.capture
                .make_room(capacity.saturating_add(std::mem::size_of::<Value>()));
            self.prefix.reserve_exact(capacity - self.prefix.len());
        }
        self.prefix.extend_from_slice(bytes);
    }
}

impl Read for ByteStreamTee {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.reader.read(buf)?;
        if n == 0 && !buf.is_empty() {
            self.capture.source_ended();
        }

        let copied = n.min(self.max_bytes.saturating_sub(self.prefix.len()));
        self.capture.overflowed |= copied < n;
        self.copy_bytes(&buf[..copied]);
        Ok(n)
    }
}

impl Drop for ByteStreamTee {
    fn drop(&mut self) {
        if self.capture.nothing_read(self.prefix.is_empty()) {
            return;
        }

        let mut prefix = std::mem::take(&mut self.prefix);
        let whole = self.capture.exhausted && !self.capture.overflowed;
        if !whole && !matches!(self.type_, ByteStreamType::Binary) {
            trim_incomplete_utf8(&mut prefix);
        }
        // `Value::memory_size` counts capacity, so spare capacity would use up the budget.
        prefix.shrink_to_fit();
        let copy = value_from_bytes(
            prefix,
            self.capture.span,
            self.type_,
            self.trim_trailing_newline && whole,
        );
        self.capture.store(copy.with_format_hint(self.preformatted));
    }
}

/// Drop a UTF-8 code point that was cut off at the end of `bytes`, so text whose copy stopped
/// partway through a character is still stored as a string.
///
/// Bytes that are invalid for any other reason, or that hold nothing but the cut-off code point,
/// are left alone.
fn trim_incomplete_utf8(bytes: &mut Vec<u8>) {
    if let Err(err) = std::str::from_utf8(bytes)
        && err.error_len().is_none()
        && err.valid_up_to() > 0
    {
        bytes.truncate(err.valid_up_to());
    }
}

/// Wrap a byte stream in a [`ByteStreamTee`], unless it has nothing to capture.
fn tee_byte_stream(
    stack: &Stack,
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    budget: usize,
    signals: Signals,
) -> PipelineData {
    let span = stream.span();
    let type_ = stream.type_();
    let preformatted = stream.is_preformatted();
    let stream_signals = stream.signals().clone();
    // External streams trim a single trailing newline when decoded to string.
    let trim_trailing_newline = stream.source().is_external();

    // No capturable bytes (e.g. stdout was null or still inherited/TTY). Do not
    // replace a prior `$ans.last` with empty binary; leave the stream for print/wait.
    // Bare interactive externals keep inherited stdout so TUI tools (`nvim`, `btm`)
    // still attach to the real terminal — capturing them would require a pipe and hang.
    let has_stdout = match stream.source() {
        ByteStreamSource::Read(_) | ByteStreamSource::File(_) => true,
        ByteStreamSource::Child(child) => child.stdout.is_some(),
    };
    if !has_stdout {
        return PipelineData::ByteStream(stream, metadata);
    }

    let Some(reader) = stream.reader() else {
        // Defensive: source said stdout exists but reader failed. Prior `$ans` left intact;
        // nothing left to print.
        return PipelineData::Empty;
    };

    let capture = StreamCapture::new(stack, metadata.clone(), signals, span, budget);
    let mut tee = ByteStreamTee::new(reader, capture, type_, trim_trailing_newline);
    // Both the forwarded stream and its replay in $ans.last retain the same text.
    tee.preformatted = preformatted;
    PipelineData::ByteStream(
        ByteStream::read(tee, span, stream_signals, type_).with_format_hint(preformatted),
        metadata,
    )
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::{LAST_VARIABLE_ID, ShellError};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[test]
    fn byte_stream_tee_keeps_a_read_failure() {
        let stack = Stack::new();
        let exit = ShellError::Exit {
            code: 7,
            abort: false,
        };
        let stream = ByteStream::from_result_iter(
            [Ok(b"1\n".to_vec()), Err(exit), Ok(b"3\n".to_vec())],
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::String,
        );

        let PipelineData::ByteStream(rebuilt, _) =
            tee_byte_stream(&stack, stream, None, 1024, Signals::empty())
        else {
            panic!("a byte stream should stay a byte stream");
        };

        let err = rebuilt.into_bytes().expect_err("the failure should remain");
        assert!(err.is_exit());
    }

    const ROOMY_BUDGET: usize = 1024 * 1024;

    /// `$ans.last` as currently stored, if any.
    fn stored_last(stack: &Stack) -> Option<Value> {
        stack
            .get_var(LAST_VARIABLE_ID, Span::test_data())
            .ok()?
            .get_data_by_key("last")
    }

    fn test_ints(range: std::ops::Range<i64>) -> Value {
        Value::test_list(range.map(Value::test_int).collect())
    }

    /// A list stream of `0..len`, tee'd, and a count of the items pulled from its source.
    fn teed_list_stream(stack: &Stack, len: i64, budget: usize) -> (ListStream, Arc<AtomicUsize>) {
        let pulled = Arc::new(AtomicUsize::new(0));
        let counter = pulled.clone();
        let source = (0..len).map(move |i| {
            counter.fetch_add(1, Ordering::Relaxed);
            Value::test_int(i)
        });
        let source = ListStream::new(source, Span::test_data(), Signals::empty());
        match tee_list_stream(stack, source, None, budget, Signals::empty()) {
            PipelineData::ListStream(stream, _) => (stream, pulled),
            other => panic!("expected a list stream, got {other:?}"),
        }
    }

    /// A byte stream of `chunks`, tee'd, and a count of the chunks pulled from its source.
    fn teed_byte_stream(
        stack: &Stack,
        chunks: &'static [&'static str],
        budget: usize,
    ) -> (Reader, Arc<AtomicUsize>) {
        let pulled = Arc::new(AtomicUsize::new(0));
        let counter = pulled.clone();
        let source = chunks.iter().map(move |chunk| {
            counter.fetch_add(1, Ordering::Relaxed);
            *chunk
        });
        let source = ByteStream::from_iter(
            source,
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::String,
        );
        match tee_byte_stream(stack, source, None, budget, Signals::empty()) {
            PipelineData::ByteStream(stream, _) => {
                (stream.reader().expect("a readable stream"), pulled)
            }
            other => panic!("expected a byte stream, got {other:?}"),
        }
    }

    /// One `read` from `reader`, as a string.
    fn read_chunk(reader: &mut Reader) -> String {
        let mut buf = [0; 64];
        let n = reader.read(&mut buf).expect("read should succeed");
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[test]
    fn list_tee_pulls_only_what_the_consumer_asks_for() {
        let stack = Stack::new();
        let (mut stream, pulled) = teed_list_stream(&stack, 3, ROOMY_BUDGET);
        assert_eq!(pulled.load(Ordering::Relaxed), 0);

        assert_eq!(stream.next_value(), Some(Value::test_int(0)));
        assert_eq!(pulled.load(Ordering::Relaxed), 1);
        assert_eq!(
            stored_last(&stack),
            None,
            "stored only once the stream ends"
        );

        while stream.next_value().is_some() {}
        drop(stream);
        assert_eq!(stored_last(&stack), Some(test_ints(0..3)));
        assert!(!stack.last_result_was_truncated());
    }

    #[test]
    fn list_tee_over_budget_still_passes_everything_through() {
        let stack = Stack::new();
        let budget = test_ints(0..2).memory_size();
        let (stream, _) = teed_list_stream(&stack, 5, budget);

        assert_eq!(stream.into_iter().count(), 5);
        assert_eq!(stored_last(&stack), Some(test_ints(0..2)));
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn list_tee_stopped_early_stores_what_passed_through() {
        let stack = Stack::new();
        let (mut stream, pulled) = teed_list_stream(&stack, 5, ROOMY_BUDGET);

        stream.next_value();
        stream.next_value();
        drop(stream);
        assert_eq!(pulled.load(Ordering::Relaxed), 2);
        assert_eq!(stored_last(&stack), Some(test_ints(0..2)));
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn list_tee_dropped_unread_keeps_the_previous_result() {
        let mut stack = Stack::new();
        stack.set_last_result(Value::test_int(42), None, ROOMY_BUDGET);

        let (stream, pulled) = teed_list_stream(&stack, 5, ROOMY_BUDGET);
        drop(stream);
        assert_eq!(pulled.load(Ordering::Relaxed), 0);
        assert_eq!(stored_last(&stack), Some(Value::test_int(42)));
        assert!(!stack.last_result_was_truncated());
    }

    /// An interrupted source ends like one that ran out, but there may have been more of it.
    #[test]
    fn list_tee_interrupted_stores_what_passed_through_as_truncated() {
        let stack = Stack::new();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let source = ListStream::new(
            (0..5).map(Value::test_int),
            Span::test_data(),
            signals.clone(),
        );
        let PipelineData::ListStream(mut stream, _) =
            tee_list_stream(&stack, source, None, ROOMY_BUDGET, signals.clone())
        else {
            panic!("expected a list stream");
        };

        stream.next_value();
        stream.next_value();
        signals.trigger();
        assert_eq!(stream.next_value(), None);
        drop(stream);
        assert_eq!(stored_last(&stack), Some(test_ints(0..2)));
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn list_tee_frees_the_previous_result_once_both_do_not_fit() {
        let mut stack = Stack::new();
        // A list costs as much as an int, so this is room for 5 ints: the previous result takes 3.
        let budget = test_ints(0..4).memory_size();
        stack.set_last_result(test_ints(10..12), None, budget);

        let (mut stream, _) = teed_list_stream(&stack, 4, budget);
        stream.next_value();
        assert_eq!(
            stored_last(&stack),
            Some(test_ints(10..12)),
            "both still fit"
        );

        stream.next_value();
        assert_eq!(stored_last(&stack), None, "both no longer fit");

        while stream.next_value().is_some() {}
        drop(stream);
        assert_eq!(stored_last(&stack), Some(test_ints(0..4)));
        assert!(!stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_reads_only_what_the_consumer_asks_for() {
        let stack = Stack::new();
        let (mut reader, pulled) = teed_byte_stream(&stack, &["ab", "cd"], ROOMY_BUDGET);
        assert_eq!(pulled.load(Ordering::Relaxed), 0);

        assert_eq!(read_chunk(&mut reader), "ab");
        assert_eq!(pulled.load(Ordering::Relaxed), 1);
        assert_eq!(
            stored_last(&stack),
            None,
            "stored only once the stream ends"
        );

        assert_eq!(read_chunk(&mut reader), "cd");
        assert_eq!(read_chunk(&mut reader), "");
        drop(reader);
        assert_eq!(stored_last(&stack), Some(Value::test_string("abcd")));
        assert!(!stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_over_budget_still_passes_everything_through() {
        let stack = Stack::new();
        let budget = std::mem::size_of::<Value>() + 3;
        let (mut reader, _) = teed_byte_stream(&stack, &["ab", "cd", "ef"], budget);

        let mut seen = String::new();
        reader
            .read_to_string(&mut seen)
            .expect("read should succeed");
        assert_eq!(seen, "abcdef");
        drop(reader);
        assert_eq!(stored_last(&stack), Some(Value::test_string("abc")));
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_keeps_literal_text_on_display_and_replay() {
        let stack = Stack::new();
        let span = Span::test_data();
        let source =
            ByteStream::read_string("hello".into(), span, Signals::empty()).with_format_hint(true);
        let data = tee_byte_stream(&stack, source, None, ROOMY_BUDGET, Signals::empty());
        let displayed = data.into_value(span).expect("read the entire stream");
        for value in [displayed, stored_last(&stack).expect("captured text")] {
            assert!(
                matches!(value, Value::String { val, preformatted: true, .. } if val == "hello")
            );
        }
    }

    #[test]
    fn byte_tee_whole_capture_decodes_only_valid_utf8() {
        let cases: &[(&[u8], Value)] = &[
            (b"", Value::test_string("")),
            (b"\xe6", Value::test_binary(b"\xe6")),
            (b"Nushell\xe6", Value::test_binary(b"Nushell\xe6")),
            (b"hello\n\xe2\x82", Value::test_binary(b"hello\n\xe2\x82")),
            (b"hello\n", Value::test_string("hello")),
            (b"hello\r\n", Value::test_string("hello")),
        ];

        for type_ in [ByteStreamType::String, ByteStreamType::Unknown] {
            for (bytes, expected) in cases {
                let stack = Stack::new();
                let span = Span::test_data();
                let signals = Signals::empty();
                let stream = ByteStream::read(*bytes, span, signals.clone(), type_);
                let reader = stream.reader().expect("a readable stream");
                let budget = std::mem::size_of::<Value>() + bytes.len();
                let capture = StreamCapture::new(&stack, None, signals, span, budget);
                let mut tee = ByteStreamTee::new(reader, capture, type_, true);

                let mut seen = Vec::new();
                tee.read_to_end(&mut seen).expect("read should succeed");
                drop(tee);
                assert_eq!(seen.as_slice(), *bytes);
                assert_eq!(
                    stored_last(&stack).as_ref(),
                    Some(expected),
                    "{type_:?} input: {bytes:?}",
                );
                assert!(!stack.last_result_was_truncated());
            }
        }
    }

    #[test]
    fn byte_tee_budget_cut_keeps_the_valid_utf8_prefix() {
        let stack = Stack::new();
        let span = Span::test_data();
        let signals = Signals::empty();
        let type_ = ByteStreamType::Unknown;
        let bytes = b"hello\n\xe2\x82\xac";
        let stream = ByteStream::read(bytes.as_slice(), span, signals.clone(), type_);
        let reader = stream.reader().expect("a readable stream");
        let budget = std::mem::size_of::<Value>() + bytes.len() - 1;
        let capture = StreamCapture::new(&stack, None, signals, span, budget);
        let mut tee = ByteStreamTee::new(reader, capture, type_, true);

        let mut seen = Vec::new();
        tee.read_to_end(&mut seen).expect("read should succeed");
        assert!(tee.capture.exhausted);
        assert!(tee.capture.overflowed);
        drop(tee);
        assert_eq!(seen, bytes);
        assert_eq!(stored_last(&stack), Some(Value::test_string("hello\n")));
        assert_eq!(
            stack.last_result_memory_size(),
            std::mem::size_of::<Value>() + "hello\n".len()
        );
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_stopped_early_stores_what_passed_through() {
        let stack = Stack::new();
        let (mut reader, pulled) = teed_byte_stream(&stack, &["ab", "cd"], ROOMY_BUDGET);

        assert_eq!(read_chunk(&mut reader), "ab");
        drop(reader);
        assert_eq!(pulled.load(Ordering::Relaxed), 1);
        assert_eq!(stored_last(&stack), Some(Value::test_string("ab")));
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_dropped_unread_keeps_the_previous_result() {
        let mut stack = Stack::new();
        stack.set_last_result(Value::test_int(42), None, ROOMY_BUDGET);

        let (reader, pulled) = teed_byte_stream(&stack, &["ab"], ROOMY_BUDGET);
        drop(reader);
        assert_eq!(pulled.load(Ordering::Relaxed), 0);
        assert_eq!(stored_last(&stack), Some(Value::test_int(42)));
        assert!(!stack.last_result_was_truncated());
    }

    /// `Value::memory_size` counts capacity, so what's left over from growing mustn't be kept.
    #[test]
    fn byte_tee_copy_that_fits_is_not_flagged_for_its_spare_capacity() {
        let stack = Stack::new();
        let budget = std::mem::size_of::<Value>() + 7;
        let (mut reader, _) = teed_byte_stream(&stack, &["ab", "cd", "ef"], budget);

        let mut seen = String::new();
        reader
            .read_to_string(&mut seen)
            .expect("read should succeed");
        drop(reader);
        assert_eq!(stored_last(&stack), Some(Value::test_string("abcdef")));
        assert!(!stack.last_result_was_truncated());
        assert_eq!(
            stack.last_result_memory_size(),
            std::mem::size_of::<Value>() + 6
        );
    }

    /// The reader checks for an interrupt before it reads, so one that lands during the read looks
    /// like the end of the stream.
    #[test]
    fn byte_tee_interrupted_during_a_read_stores_what_passed_through_as_truncated() {
        let stack = Stack::new();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let interrupt = signals.clone();
        let source = std::iter::once("ab").chain(std::iter::from_fn(move || {
            interrupt.trigger();
            None
        }));
        let source = ByteStream::from_iter(
            source,
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::String,
        );
        let PipelineData::ByteStream(stream, _) =
            tee_byte_stream(&stack, source, None, ROOMY_BUDGET, signals)
        else {
            panic!("expected a byte stream");
        };
        let mut reader = stream.reader().expect("a readable stream");

        assert_eq!(read_chunk(&mut reader), "ab");
        assert_eq!(read_chunk(&mut reader), "");
        drop(reader);
        assert_eq!(stored_last(&stack), Some(Value::test_string("ab")));
        assert!(stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_frees_the_previous_result_once_both_do_not_fit() {
        let mut stack = Stack::new();
        let previous = Value::test_string("x".repeat(50));
        let budget = previous.memory_size() + std::mem::size_of::<Value>() + 50;
        stack.set_last_result(previous.clone(), None, budget);

        let chunks = &["0123456789012345678901234567890123456789012345678 ", "tail"];
        let (mut reader, _) = teed_byte_stream(&stack, chunks, budget);
        read_chunk(&mut reader);
        assert_eq!(stored_last(&stack), Some(previous), "both still fit");

        read_chunk(&mut reader);
        assert_eq!(stored_last(&stack), None, "both no longer fit");

        read_chunk(&mut reader);
        drop(reader);
        assert_eq!(
            stored_last(&stack),
            Some(Value::test_string(chunks.concat()))
        );
        assert!(!stack.last_result_was_truncated());
    }

    #[test]
    fn byte_tee_copy_never_grows_past_the_budget() {
        let stack = Stack::new();
        let source = ByteStream::from_iter(
            ["x".repeat(60), "x".repeat(20), "x".repeat(60)],
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::String,
        );
        let reader = source.reader().expect("a readable stream");
        let budget = std::mem::size_of::<Value>() + 100;
        let capture = StreamCapture::new(&stack, None, Signals::empty(), Span::test_data(), budget);
        let mut tee = ByteStreamTee::new(reader, capture, ByteStreamType::String, false);

        let mut buf = [0; 64];
        while tee.read(&mut buf).expect("read should succeed") > 0 {}
        assert_eq!(tee.prefix.len(), 100);
        assert_eq!(tee.prefix.capacity(), 100);
    }
}
