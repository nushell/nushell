use super::length::string_type_error;
use crate::strings::{ChunkWriter, Utf8Validator};
use nu_cmd_base::input_handler::{CmdArgument, operate};
use nu_engine::command_prelude::*;
use nu_protocol::{ByteStream, ByteStreamType, PipelineMetadata, Signals};

struct Arguments {
    pattern: Vec<u8>,
    end: bool,
    all: bool,
    cell_paths: Option<Vec<CellPath>>,
}

impl CmdArgument for Arguments {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

#[derive(Clone)]
pub struct BytesIndexOf;

impl Command for BytesIndexOf {
    fn name(&self) -> &str {
        "bytes index-of"
    }

    fn signature(&self) -> Signature {
        Signature::build("bytes index-of")
            .input_output_types(vec![
                (Type::Binary, Type::Any),
                // FIXME: this shouldn't be needed, cell paths should work with the two
                // above
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .required(
                "pattern",
                SyntaxShape::Binary,
                "The pattern to find index of.",
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, find the indexes at the given cell paths.",
            )
            .switch("all", "Returns all matched indices.", Some('a'))
            .switch("end", "Search from the end of the binary.", Some('e'))
            .category(Category::Bytes)
    }

    fn description(&self) -> &str {
        "Returns start index of first occurrence of pattern in bytes, or -1 if no match."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["pattern", "match", "find", "search"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let pattern: Spanned<Vec<u8>> = call.req(engine_state, stack, 0)?;
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 1)?;
        let cell_paths = (!cell_paths.is_empty()).then_some(cell_paths);

        if pattern.item.is_empty() {
            return Err(ShellError::TypeMismatch {
                err_message: "the pattern to find cannot be empty".to_string(),
                span: pattern.span,
            });
        }

        let arg = Arguments {
            pattern: pattern.item,
            end: call.has_flag(engine_state, stack, "end")?,
            all: call.has_flag(engine_state, stack, "all")?,
            cell_paths,
        };

        if arg.cell_paths.is_none()
            && let PipelineData::ByteStream(stream, metadata) = input
        {
            return stream_index_of(stream, metadata, &arg, call.head, engine_state.signals());
        }

        operate(index_of, arg, input, call.head, engine_state.signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Returns index of pattern in bytes.",
                example: " 0x[33 44 55 10 01 13 44 55] | bytes index-of 0x[44 55]",
                result: Some(Value::test_int(1)),
            },
            Example {
                description: "Returns index of pattern, search from end.",
                example: " 0x[33 44 55 10 01 13 44 55] | bytes index-of --end 0x[44 55]",
                result: Some(Value::test_int(6)),
            },
            Example {
                description: "Returns all matched index.",
                example: " 0x[33 44 55 10 01 33 44 33 44] | bytes index-of --all 0x[33 44]",
                result: Some(Value::test_list(vec![
                    Value::test_int(0),
                    Value::test_int(5),
                    Value::test_int(7),
                ])),
            },
            Example {
                description: "Returns all matched index, searching from end.",
                example: " 0x[33 44 55 10 01 33 44 33 44] | bytes index-of --all --end 0x[33 44]",
                result: Some(Value::test_list(vec![
                    Value::test_int(7),
                    Value::test_int(5),
                    Value::test_int(0),
                ])),
            },
            Example {
                description: "Returns index of pattern for specific column.",
                example: " [[ColA ColB ColC]; [0x[11 12 13] 0x[14 15 16] 0x[17 18 19]]] | bytes index-of 0x[11] ColA ColC",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "ColA" => Value::test_int(0),
                    "ColB" => Value::binary(vec![0x14, 0x15, 0x16], Span::test_data()),
                    "ColC" => Value::test_int(-1),
                })])),
            },
        ]
    }
}

fn index_of(val: &Value, args: &Arguments, span: Span) -> Value {
    let val_span = val.span();
    match val {
        Value::Binary { val, .. } => index_of_impl(val, args, val_span),
        // Propagate errors by explicitly matching them before the final case.
        Value::Error { .. } => val.clone(),
        other => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "binary".into(),
                wrong_type: other.get_type().to_string(),
                dst_span: span,
                src_span: other.span(),
            },
            span,
        ),
    }
}

fn index_of_impl(input: &[u8], arg: &Arguments, span: Span) -> Value {
    if arg.all {
        search_all_index(input, &arg.pattern, arg.end, span)
    } else {
        let mut iter = input.windows(arg.pattern.len());

        if arg.end {
            Value::int(
                iter.rev()
                    .position(|sub_bytes| sub_bytes == arg.pattern)
                    .map(|x| (input.len() - arg.pattern.len() - x) as i64)
                    .unwrap_or(-1),
                span,
            )
        } else {
            Value::int(
                iter.position(|sub_bytes| sub_bytes == arg.pattern)
                    .map(|x| x as i64)
                    .unwrap_or(-1),
                span,
            )
        }
    }
}

fn search_all_index(input: &[u8], pattern: &[u8], from_end: bool, span: Span) -> Value {
    let mut result = vec![];
    if from_end {
        let (mut left, mut right) = (
            input.len() as isize - pattern.len() as isize,
            input.len() as isize,
        );
        while left >= 0 {
            if &input[left as usize..right as usize] == pattern {
                result.push(Value::int(left as i64, span));
                left -= pattern.len() as isize;
                right -= pattern.len() as isize;
            } else {
                left -= 1;
                right -= 1;
            }
        }
        Value::list(result, span)
    } else {
        // doing find stuff.
        let (mut left, mut right) = (0, pattern.len());
        let input_len = input.len();
        let pattern_len = pattern.len();
        while right <= input_len {
            if &input[left..right] == pattern {
                result.push(Value::int(left as i64, span));
                left += pattern_len;
                right += pattern_len;
            } else {
                left += 1;
                right += 1;
            }
        }

        Value::list(result, span)
    }
}

/// Find the pattern in a [`ByteStream`] without ever buffering the full payload.
///
/// The stream is always drained with [`ByteStream::write_to`], so Ctrl-C checks and child
/// process exit errors behave like `ByteStream::into_value()`. UTF-8 validation decides whether
/// an [`ByteStreamType::Unknown`] stream is a string (type error) or binary (match result).
fn stream_index_of(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    arg: &Arguments,
    head: Span,
    signals: &Signals,
) -> Result<PipelineData, ShellError> {
    let span = stream.span();
    let stream_type = stream.type_();
    signals.check(&span)?;

    let mut matcher = StreamMatcher::new(arg);
    let mut validator = Utf8Validator::new();
    let mut interrupt = None;

    stream.write_to(ChunkWriter(|bytes: &[u8]| {
        if interrupt.is_none() {
            interrupt = signals.check(&span).err();
        }
        if stream_type != ByteStreamType::Binary {
            validator.feed(bytes, |_| ());
        }
        matcher.feed(bytes);
    }))?;

    if let Some(err) = interrupt {
        return Err(err);
    }

    match (stream_type, validator.finish()) {
        (ByteStreamType::Binary, _) | (ByteStreamType::Unknown, Err(_)) => {
            let value = matcher.finish(span);
            Ok(value.into_pipeline_data_with_metadata(metadata))
        }
        (_, Ok(())) => Ok(string_type_error(head, span, metadata)),
        (ByteStreamType::String, Err(failure)) => Err(failure.into_shell_error(span)),
    }
}

/// An arithmetic progression of absolute match positions, in increasing order.
///
/// `step == 0` means a singleton run (`first == last`). Positions in a run are
/// `first, first + step, ..., last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MatchRun {
    first: u64,
    last: u64,
    step: u64,
}

impl MatchRun {
    fn singleton(pos: u64) -> Self {
        Self {
            first: pos,
            last: pos,
            step: 0,
        }
    }
}

/// Sliding-window matcher over stream chunks, holding at most `pattern.len() - 1` overlap bytes.
struct StreamMatcher<'a> {
    pattern: &'a [u8],
    end: bool,
    all: bool,
    tail: Vec<u8>,
    /// Absolute offset of `tail[0]`, i.e. the start offset of the current window.
    offset: u64,
    first: Option<u64>,
    last: Option<u64>,
    /// Smallest start offset still allowed after a greedy forward match.
    next: u64,
    /// Selected offsets for `--all` without `--end`.
    matches: Vec<u64>,
    /// Compressed raw match positions for `--all --end`.
    runs: Vec<MatchRun>,
    done: bool,
}

impl<'a> StreamMatcher<'a> {
    fn new(arg: &'a Arguments) -> Self {
        let keep = arg.pattern.len().saturating_sub(1);
        Self {
            pattern: &arg.pattern,
            end: arg.end,
            all: arg.all,
            tail: Vec::with_capacity(keep.saturating_mul(2)),
            offset: 0,
            first: None,
            last: None,
            next: 0,
            matches: Vec::new(),
            runs: Vec::new(),
            done: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.done || bytes.is_empty() {
            return;
        }
        let m = self.pattern.len();
        let keep = m - 1;
        let t = self.tail.len();
        if t + bytes.len() < m {
            self.tail.extend_from_slice(bytes);
            return;
        }

        // Check cross-boundary windows that start in `self.tail` and end in `bytes`.
        if t > 0 {
            let prefix_len = keep.min(bytes.len());
            self.tail.extend_from_slice(&bytes[..prefix_len]);
            let base = self.offset;
            for i in 0..=(self.tail.len() - m) {
                if &self.tail[i..i + m] == self.pattern {
                    self.record(base + i as u64);
                    if self.done {
                        return;
                    }
                }
            }
        }

        // Check windows lying completely inside `bytes`.
        let bytes_offset = self.offset + t as u64;
        if bytes.len() >= m {
            for (i, win) in bytes.windows(m).enumerate() {
                if win == self.pattern {
                    self.record(bytes_offset + i as u64);
                    if self.done {
                        return;
                    }
                }
            }
        }

        // Retain the last `m - 1` bytes for the next chunk boundary.
        let drop_n = t + bytes.len() - keep;
        if keep == 0 {
            self.tail.clear();
        } else if bytes.len() >= keep {
            self.tail.clear();
            self.tail.extend_from_slice(&bytes[bytes.len() - keep..]);
        } else {
            self.tail.drain(..drop_n);
        }
        self.offset += drop_n as u64;
    }

    fn record(&mut self, pos: u64) {
        match (self.all, self.end) {
            (false, false) => {
                self.first = Some(pos);
                self.done = true;
            }
            (false, true) => self.last = Some(pos),
            (true, false) => {
                if pos >= self.next {
                    self.matches.push(pos);
                    self.next = pos + self.pattern.len() as u64;
                }
            }
            (true, true) => self.push_run(pos),
        }
    }

    /// Record a raw match for `--all --end` as an arithmetic progression, so dense
    /// overlapping matches use space proportional to the number of runs, not offsets.
    fn push_run(&mut self, pos: u64) {
        if let Some(run) = self.runs.last_mut() {
            if run.step == 0 {
                run.step = pos - run.last;
                run.last = pos;
                return;
            }
            if pos - run.last == run.step {
                run.last = pos;
                return;
            }
        }
        self.runs.push(MatchRun::singleton(pos));
    }

    fn finish(self, span: Span) -> Value {
        if self.all {
            let offsets: Vec<u64> = if self.end {
                // `search_all_index(..., from_end = true)` walks windows right-to-left,
                // jumping back by the pattern length after each match. Expand each run
                // backwards lazily, keeping only the selected offsets.
                let m = self.pattern.len() as u64;
                let mut selected = Vec::new();
                let mut last_selected: Option<u64> = None;
                for run in self.runs.iter().rev() {
                    let mut pos = run.last;
                    loop {
                        if last_selected.is_none_or(|prev| pos + m <= prev) {
                            selected.push(pos);
                            last_selected = Some(pos);
                        }
                        if pos == run.first {
                            break;
                        }
                        let step = run.step;
                        if pos < step {
                            break;
                        }
                        pos -= step;
                    }
                }
                selected
            } else {
                self.matches
            };
            Value::list(
                offsets
                    .into_iter()
                    .map(|pos| Value::int(pos as i64, span))
                    .collect(),
                span,
            )
        } else {
            let found = if self.end { self.last } else { self.first };
            Value::int(found.map_or(-1, |pos| pos as i64), span)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::DataSource;
    use std::io::{self, Read};
    use std::sync::{Arc, atomic::AtomicBool};

    struct ChunkedReader {
        data: Vec<u8>,
        pos: usize,
        chunk_size: usize,
    }

    impl Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let rem = self.data.len().saturating_sub(self.pos);
            if rem == 0 {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk_size).min(rem);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "read failed"))
        }
    }

    fn args(pattern: &[u8], end: bool, all: bool) -> Arguments {
        Arguments {
            pattern: pattern.to_vec(),
            end,
            all,
            cell_paths: None,
        }
    }

    fn chunked_stream(
        data: &[u8],
        chunk_size: usize,
        ty: ByteStreamType,
        span: Span,
    ) -> ByteStream {
        ByteStream::read(
            ChunkedReader {
                data: data.to_vec(),
                pos: 0,
                chunk_size,
            },
            span,
            Signals::empty(),
            ty,
        )
    }

    fn streaming_value(
        data: &[u8],
        chunk_size: usize,
        ty: ByteStreamType,
        arg: &Arguments,
        src_span: Span,
        head: Span,
    ) -> Value {
        let stream = chunked_stream(data, chunk_size, ty, src_span);
        let out = stream_index_of(stream, None, arg, head, &Signals::empty()).unwrap();
        out.into_value(head).unwrap()
    }

    fn sample_metadata() -> Option<PipelineMetadata> {
        Some(PipelineMetadata {
            data_source: DataSource::FilePath("sample.bin".into()),
            content_type: Some("application/octet-stream".into()),
            ..Default::default()
        })
    }

    fn assert_string_type_error(
        out: PipelineData,
        head: Span,
        src_span: Span,
        md: Option<&PipelineMetadata>,
    ) {
        assert_eq!(out.metadata_ref(), md);
        match out {
            PipelineData::Value(Value::Error { error, .. }, _) => {
                assert!(matches!(
                    *error,
                    ShellError::OnlySupportsThisInputType {
                        ref exp_input_type,
                        ref wrong_type,
                        dst_span,
                        src_span: s,
                    } if exp_input_type == "binary"
                        && wrong_type == "string"
                        && dst_span == head
                        && s == src_span
                ));
            }
            other => panic!("expected Value::Error, got {other:?}"),
        }
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(BytesIndexOf)
    }

    #[test]
    fn stream_index_of_matches_index_of_impl_across_chunk_sizes_and_flags() {
        let cases: &[(&[u8], &[u8])] = &[
            (b"", &[0xaa, 0x55]),
            (b"abc", &[0xaa, 0xbb, 0xcc, 0xdd]),
            (
                &[0x33, 0x44, 0x55, 0x10, 0x01, 0x13, 0x44, 0x55],
                &[0x44, 0x55],
            ),
            (
                &[0x33, 0x44, 0x55, 0x10, 0x01, 0x33, 0x44, 0x33, 0x44],
                &[0x33, 0x44],
            ),
            (&[0xaa, 0xaa, 0xaa], &[0xaa, 0xaa]),
            (&[0xaa, 0xaa, 0xaa, 0xaa], &[0xaa, 0xaa]),
            (&[0xaa, 0xaa, 0xaa, 0xaa, 0xaa], &[0xaa, 0xaa]),
            (&[0x12, 0x34, 0x12, 0x34, 0x12], &[0x12, 0x34]),
            (&[0x12, 0x34, 0x12, 0x34, 0x12], &[0x34, 0x12]),
            (&[0xaa; 11], &[0xaa, 0xaa]),
            (b"aaa", b"a"),
            (b"hello world", b"world"),
            (&[0xff, 0x12, 0x34, 0xff], &[0x12, 0x34]),
        ];
        let span = Span::new(7, 17);

        for &(payload, pattern) in cases {
            for (end, all) in [(false, false), (true, false), (false, true), (true, true)] {
                let arg = args(pattern, end, all);
                let expected = index_of_impl(payload, &arg, span);
                for chunk_size in [1, 2, 3, 7, 64, 8192] {
                    let val = streaming_value(
                        payload,
                        chunk_size,
                        ByteStreamType::Binary,
                        &arg,
                        span,
                        span,
                    );
                    assert_eq!(
                        val, expected,
                        "payload={payload:?} pattern={pattern:?} end={end} all={all} chunk_size={chunk_size}"
                    );
                }
            }
        }
    }

    #[test]
    fn stream_index_of_all_end_reproduces_reverse_greedy_matches() {
        let cases: &[(&[u8], &[u8], &[i64])] = &[
            (&[0x33, 0x33, 0x33], &[0x33, 0x33], &[1]),
            (&[0xaa, 0xaa, 0xaa, 0xaa], &[0xaa, 0xaa], &[2, 0]),
            (&[0xaa, 0xaa, 0xaa, 0xaa, 0xaa], &[0xaa, 0xaa], &[3, 1]),
            (&[0x12, 0x34, 0x12, 0x34, 0x12], &[0x12, 0x34], &[2, 0]),
        ];
        let span = Span::new(2, 9);

        for &(payload, pattern, expected) in cases {
            let arg = args(pattern, true, true);
            let reference = index_of_impl(payload, &arg, span);
            let want: Vec<Value> = expected.iter().map(|&pos| Value::int(pos, span)).collect();
            assert_eq!(reference, Value::list(want, span));
            for chunk_size in [1, 2, 3, 7, 64, 8192] {
                let val = streaming_value(
                    payload,
                    chunk_size,
                    ByteStreamType::Binary,
                    &arg,
                    span,
                    span,
                );
                assert_eq!(
                    val, reference,
                    "payload={payload:?} pattern={pattern:?} chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn stream_index_of_all_end_compresses_dense_overlapping_matches() {
        let span = Span::test_data();
        // 8 MiB of one repeated byte with a 1 KiB pattern: every window matches.
        let payload = vec![0xaa; 8 * 1024 * 1024];
        let pattern = vec![0xaa; 1024];
        let arg = args(&pattern, true, true);

        // The raw matches form exactly one run with step 1.
        let mut matcher = StreamMatcher::new(&arg);
        for chunk in payload.chunks(8192) {
            matcher.feed(chunk);
        }
        let last_match = (payload.len() - pattern.len()) as u64;
        assert_eq!(
            matcher.runs,
            vec![MatchRun {
                first: 0,
                last: last_match,
                step: 1,
            }]
        );

        // Reverse greedy selection jumps back by the pattern length on each match.
        let val = matcher.finish(span);
        let mut expected = Vec::new();
        let mut pos = last_match;
        while pos >= 1024 {
            expected.push(Value::int(pos as i64, span));
            pos -= 1024;
        }
        expected.push(Value::int(0, span));
        assert_eq!(val, Value::list(expected, span));
    }

    #[test]
    fn stream_index_of_all_end_multi_run_periodic_matches_reference() {
        let span = Span::test_data();
        // Periodic clusters break the arithmetic progression into several runs.
        let mut payload = Vec::new();
        for _ in 0..64 {
            payload.extend([0xaa; 7]);
            payload.extend([0xbb; 3]);
        }
        let pattern = vec![0xaa; 3];
        let arg = args(&pattern, true, true);
        let reference = index_of_impl(&payload, &arg, span);

        for chunk_size in [1, 2, 3, 7, 64, 1024, 8192] {
            let mut matcher = StreamMatcher::new(&arg);
            for chunk in payload.chunks(chunk_size) {
                matcher.feed(chunk);
            }
            assert!(matcher.runs.len() > 1, "expected multiple compressed runs");
            assert_eq!(matcher.finish(span), reference, "chunk_size={chunk_size}");
        }

        for chunk_size in [1, 3, 7, 64, 8192] {
            let val = streaming_value(
                &payload,
                chunk_size,
                ByteStreamType::Binary,
                &arg,
                span,
                span,
            );
            assert_eq!(val, reference, "chunk_size={chunk_size}");
        }
    }

    #[test]
    fn stream_index_of_matches_on_large_payload_across_chunk_boundaries() {
        let mut payload: Vec<u8> = (0u8..=255).cycle().take(20_000).collect();
        // Straddle the 8192-byte `copy_with_signals` chunk boundary.
        payload[8191..8193].copy_from_slice(&[0x12, 0x34]);
        let pattern = [0x12, 0x34];
        let src_span = Span::new(10, 20);
        let head = Span::new(30, 40);
        let md = sample_metadata();

        for ty in [ByteStreamType::Binary, ByteStreamType::Unknown] {
            for (end, all) in [(false, false), (true, false), (false, true), (true, true)] {
                let arg = args(&pattern, end, all);
                let expected = index_of_impl(&payload, &arg, src_span);
                for chunk_size in [1, 2, 3, 7, 64, 8192] {
                    let stream = chunked_stream(&payload, chunk_size, ty, src_span);
                    let out =
                        stream_index_of(stream, md.clone(), &arg, head, &Signals::empty()).unwrap();
                    assert_eq!(out.metadata_ref(), md.as_ref());
                    let val = out.into_value(head).unwrap();
                    assert_eq!(val.span(), src_span);
                    assert_eq!(
                        val, expected,
                        "ty={ty:?} end={end} all={all} chunk_size={chunk_size}"
                    );
                }
            }
        }
    }

    #[test]
    fn stream_index_of_empty_binary_unknown_and_string_streams() {
        let src_span = Span::new(5, 10);
        let head = Span::new(15, 20);
        let md = sample_metadata();

        for (end, all) in [(false, false), (true, false), (false, true), (true, true)] {
            let arg = args(&[0xaa, 0xbb], end, all);
            let expected = index_of_impl(b"", &arg, src_span);
            for chunk_size in [1, 2, 3, 7, 64, 8192] {
                let stream = chunked_stream(b"", chunk_size, ByteStreamType::Binary, src_span);
                let out =
                    stream_index_of(stream, md.clone(), &arg, head, &Signals::empty()).unwrap();
                assert_eq!(out.metadata_ref(), md.as_ref());
                let val = out.into_value(head).unwrap();
                assert_eq!(val.span(), src_span);
                assert_eq!(val, expected);
            }
        }

        // An empty Unknown or String stream is valid UTF-8, so it classifies as string.
        for ty in [ByteStreamType::Unknown, ByteStreamType::String] {
            let stream = ByteStream::read(io::empty(), src_span, Signals::empty(), ty);
            let arg = args(&[0xaa], false, false);
            let out = stream_index_of(stream, md.clone(), &arg, head, &Signals::empty()).unwrap();
            assert_string_type_error(out, head, src_span, md.as_ref());
        }
    }

    #[test]
    fn stream_index_of_classifies_string_unknown_and_binary_streams() {
        let src_span = Span::new(1, 2);
        let head = Span::new(3, 4);
        let md = sample_metadata();
        let arg = args(&[0x68, 0x65], true, true);

        // Valid UTF-8 String and Unknown streams are strings, regardless of flags.
        for ty in [ByteStreamType::String, ByteStreamType::Unknown] {
            for chunk_size in [1, 2, 3, 7, 64, 8192] {
                let stream = chunked_stream(b"hello", chunk_size, ty, src_span);
                let out =
                    stream_index_of(stream, md.clone(), &arg, head, &Signals::empty()).unwrap();
                assert_string_type_error(out, head, src_span, md.as_ref());
            }
        }

        // A Binary stream is always binary, even when its payload is valid UTF-8.
        for chunk_size in [1, 2, 3, 7, 64, 8192] {
            let val = streaming_value(
                b"hello",
                chunk_size,
                ByteStreamType::Binary,
                &arg,
                src_span,
                head,
            );
            assert_eq!(val, index_of_impl(b"hello", &arg, src_span));
        }

        // Invalid UTF-8 in an Unknown stream is binary and yields the match result.
        let bad = [b'a', 0xff, b'b', 0x68, 0x65, 0xff];
        for chunk_size in [1, 2, 3, 7, 64, 8192] {
            let stream = chunked_stream(&bad, chunk_size, ByteStreamType::Unknown, src_span);
            let out = stream_index_of(stream, md.clone(), &arg, head, &Signals::empty()).unwrap();
            assert_eq!(out.metadata_ref(), md.as_ref());
            let val = out.into_value(head).unwrap();
            assert_eq!(val.span(), src_span);
            assert_eq!(val, index_of_impl(&bad, &arg, src_span));
        }

        // Invalid UTF-8 in a tagged String stream is a direct NonUtf8 error at the stream span.
        let bad_string = vec![b'a', 0xe0, 0x80, 0xaf];
        let expected_msg = String::from_utf8(bad_string.clone())
            .unwrap_err()
            .to_string();
        let stream = chunked_stream(&bad_string, 1, ByteStreamType::String, src_span);
        let err = stream_index_of(stream, md, &arg, head, &Signals::empty()).unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_msg
        ));
    }

    #[test]
    fn stream_index_of_respects_interrupt_signal() {
        let arg = args(&[0u8], false, false);

        // The stream's own signals are checked by `write_to` between chunks.
        let interrupted = Arc::new(AtomicBool::new(true));
        let signals = Signals::new(interrupted);
        let stream = ByteStream::read(
            io::Cursor::new(vec![0u8; 64]),
            Span::test_data(),
            signals.clone(),
            ByteStreamType::Binary,
        );
        let err =
            stream_index_of(stream, None, &arg, Span::test_data(), &Signals::empty()).unwrap_err();
        assert!(matches!(err, ShellError::Interrupted { .. }));
        assert!(signals.interrupted());

        // The engine's signals are checked as well.
        let interrupted = Arc::new(AtomicBool::new(true));
        let signals = Signals::new(interrupted);
        let stream = ByteStream::read(
            io::Cursor::new(vec![0u8; 64]),
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let err = stream_index_of(stream, None, &arg, Span::test_data(), &signals).unwrap_err();
        assert!(matches!(err, ShellError::Interrupted { .. }));
    }

    #[test]
    fn stream_index_of_propagates_reader_io_error() {
        let arg = args(&[0xaa], false, false);
        let stream = ByteStream::read(
            FailingReader,
            Span::test_data(),
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let err =
            stream_index_of(stream, None, &arg, Span::test_data(), &Signals::empty()).unwrap_err();
        assert!(matches!(err, ShellError::Io(..)));
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_index_of_child_exit_precedes_match_and_type_errors() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        // The first byte already matches, so `!all && !end` stops scanning early.
        for (payload, ty) in [
            (b"\x33\x44hello".as_slice(), ByteStreamType::Binary),
            (b"\x33\x44hello".as_slice(), ByteStreamType::Unknown),
            (b"hello".as_slice(), ByteStreamType::String),
            (b"hello".as_slice(), ByteStreamType::Unknown),
        ] {
            for (end, all) in [(false, false), (true, false), (false, true), (true, true)] {
                let arg = args(&[0x33], end, all);
                let (reader, mut writer) = os_pipe::pipe().unwrap();
                writer.write_all(payload).unwrap();
                drop(writer);
                let (tx, rx) = mpsc::channel();
                tx.send(Ok(ExitStatus::Exited(7))).unwrap();
                let child = ChildProcess::from_raw(Some(reader), None, Some(rx), Span::test_data());
                let stream = ByteStream::new(
                    ByteStreamSource::Child(Box::new(child)),
                    Span::test_data(),
                    Signals::empty(),
                    ty,
                );
                let err = stream_index_of(stream, None, &arg, Span::test_data(), &Signals::empty())
                    .unwrap_err();
                assert!(matches!(
                    err,
                    ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7
                ));
            }
        }
    }
}
