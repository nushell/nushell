mod case;
mod contains;
mod distance;
mod ends_with;
mod escape_regex;
mod expand;
mod index_of;
mod join;
mod length;
mod replace;
mod reverse;
mod starts_with;
mod stats;
mod substring;
mod trim;

pub use case::*;
pub use contains::StrContains;
pub use distance::StrDistance;
pub use ends_with::StrEndswith;
pub use escape_regex::StrEscapeRegex;
pub use expand::StrExpand;
pub use index_of::StrIndexOf;
pub use join::*;
pub use length::StrLength;
pub use replace::StrReplace;
pub use reverse::StrReverse;
pub use starts_with::StrStartsWith;
pub use stats::StrStats;
pub use substring::StrSubstring;
pub use trim::StrTrim;

use nu_protocol::{
    ByteStream, ByteStreamType, IntoPipelineData, PipelineData, PipelineMetadata, ShellError, Span,
    Value,
};
use nu_utils::IgnoreCaseExt;
use std::borrow::Cow;
use std::io::{self, Write};

/// Passes each chunk [`ByteStream::write_to`] reads to a closure.
pub(crate) struct ChunkWriter<F>(pub(crate) F);

impl<F: FnMut(&[u8])> Write for ChunkWriter<F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (self.0)(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Joins chunks of text into whole lines, so they can be counted piece by piece.
#[derive(Default)]
pub(super) struct LineBuffer(String);

impl LineBuffer {
    /// Adds `chunk`, passing everything up to its last `\n` to `count`.
    pub(super) fn push(&mut self, chunk: &str, count: impl FnOnce(&str)) {
        let (lines, rest) = chunk.split_at(chunk.rfind('\n').map_or(0, |i| i + 1));
        if !lines.is_empty() {
            if self.0.is_empty() {
                count(lines);
            } else {
                self.0.push_str(lines);
                count(&self.0);
                self.0.clear();
            }
        }
        self.0.push_str(rest);
    }

    /// Passes any remaining buffered text to `count`.
    pub(super) fn finish(self, count: impl FnOnce(&str)) {
        if !self.0.is_empty() {
            count(&self.0);
        }
    }
}

/// Exact UTF-8 decoding failure matching `std::str::Utf8Error` Display formatting
/// across arbitrary streaming chunk boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Utf8Failure {
    pub(crate) valid_up_to: u64,
    pub(crate) error_len: Option<usize>,
}

impl Utf8Failure {
    pub(crate) fn into_shell_error(self, span: Span) -> ShellError {
        let msg = match self.error_len {
            Some(len) => format!(
                "invalid utf-8 sequence of {len} bytes from index {}",
                self.valid_up_to
            ),
            None => format!(
                "incomplete utf-8 byte sequence from index {}",
                self.valid_up_to
            ),
        };
        ShellError::NonUtf8Custom { span, msg }
    }
}

/// Incremental UTF-8 validator with O(1) memory (3-byte carry buffer).
///
/// Tracks the exact absolute byte offset and `error_len` of the first UTF-8 failure.
/// Once a failure is recorded, subsequent `feed` calls become no-ops so callers can
/// keep draining the underlying stream to EOF without losing the original error.
#[derive(Default)]
pub(crate) struct Utf8Validator {
    carry: [u8; 3],
    carry_len: usize,
    consumed: u64,
    failure: Option<Utf8Failure>,
}

impl Utf8Validator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes into the validator, invoking `on_valid` for each validated UTF-8 slice.
    pub(crate) fn feed(&mut self, chunk: &[u8], mut on_valid: impl FnMut(&str)) {
        if self.failure.is_some() || chunk.is_empty() {
            return;
        }

        let mut rest = chunk;

        // Complete any trailing 1..=3 byte sequence carried from the previous chunk.
        if self.carry_len > 0 {
            let mut tmp = [0u8; 4];
            tmp[..self.carry_len].copy_from_slice(&self.carry[..self.carry_len]);
            let take = rest.len().min(4 - self.carry_len);
            tmp[self.carry_len..self.carry_len + take].copy_from_slice(&rest[..take]);
            let combined_len = self.carry_len + take;

            match std::str::from_utf8(&tmp[..combined_len]) {
                Ok(valid) => {
                    on_valid(valid);
                    self.consumed = self.consumed.saturating_add(combined_len as u64);
                    self.carry_len = 0;
                    rest = &rest[take..];
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&tmp[..valid_up_to]) {
                            on_valid(valid);
                        }
                        let used_from_rest = valid_up_to.saturating_sub(self.carry_len);
                        self.consumed = self.consumed.saturating_add(valid_up_to as u64);
                        self.carry_len = 0;
                        rest = &rest[used_from_rest..];
                    } else if let Some(error_len) = err.error_len() {
                        self.failure = Some(Utf8Failure {
                            valid_up_to: self.consumed,
                            error_len: Some(error_len),
                        });
                        return;
                    } else {
                        // Still incomplete (combined_len <= 3); wait for more bytes.
                        self.carry[..combined_len].copy_from_slice(&tmp[..combined_len]);
                        self.carry_len = combined_len;
                        return;
                    }
                }
            }
        }

        if rest.is_empty() {
            return;
        }

        match std::str::from_utf8(rest) {
            Ok(valid) => {
                on_valid(valid);
                self.consumed = self.consumed.saturating_add(rest.len() as u64);
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if let Some(error_len) = err.error_len() {
                    self.failure = Some(Utf8Failure {
                        valid_up_to: self.consumed.saturating_add(valid_up_to as u64),
                        error_len: Some(error_len),
                    });
                    return;
                }
                if valid_up_to > 0 {
                    if let Ok(valid) = std::str::from_utf8(&rest[..valid_up_to]) {
                        on_valid(valid);
                    }
                    self.consumed = self.consumed.saturating_add(valid_up_to as u64);
                }
                let rem = &rest[valid_up_to..];
                self.carry[..rem.len()].copy_from_slice(rem);
                self.carry_len = rem.len();
            }
        }
    }

    /// Finalize validation at EOF, reporting any recorded failure or truncated trailing sequence.
    pub(crate) fn finish(self) -> Result<(), Utf8Failure> {
        if let Some(failure) = self.failure {
            Err(failure)
        } else if self.carry_len > 0 {
            Err(Utf8Failure {
                valid_up_to: self.consumed,
                error_len: None,
            })
        } else {
            Ok(())
        }
    }
}

/// Pending trailing newline bytes held back when trimming one trailing `\n` or `\r\n`
/// from external process streams (`ByteStreamSource::is_external()`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingNewline {
    None,
    Cr,
    Lf,
    CrLf,
}

impl PendingNewline {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Cr => "\r",
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

fn emit_with_trim(pending: &mut PendingNewline, mut chunk: &str, on_chunk: &mut impl FnMut(&str)) {
    if chunk.is_empty() {
        return;
    }

    if *pending == PendingNewline::Cr && chunk.starts_with('\n') {
        if chunk.len() == 1 {
            *pending = PendingNewline::CrLf;
            return;
        }
        on_chunk("\r\n");
        *pending = PendingNewline::None;
        chunk = &chunk[1..];
    } else if *pending != PendingNewline::None {
        on_chunk(pending.as_str());
        *pending = PendingNewline::None;
    }

    if let Some(prefix) = chunk.strip_suffix("\r\n") {
        if !prefix.is_empty() {
            on_chunk(prefix);
        }
        *pending = PendingNewline::CrLf;
    } else if let Some(prefix) = chunk.strip_suffix('\n') {
        if !prefix.is_empty() {
            on_chunk(prefix);
        }
        *pending = PendingNewline::Lf;
    } else if let Some(prefix) = chunk.strip_suffix('\r') {
        if !prefix.is_empty() {
            on_chunk(prefix);
        }
        *pending = PendingNewline::Cr;
    } else {
        on_chunk(chunk);
    }
}

pub(super) fn maybe_fold_case(s: &str, case_insensitive: bool) -> Cow<'_, str> {
    if case_insensitive {
        Cow::Owned(s.to_folded_case())
    } else {
        Cow::Borrowed(s)
    }
}

pub(super) fn finish_utf8_stream(
    outcome: Utf8StreamOutcome,
    head: Span,
    stream_span: Span,
    metadata: Option<PipelineMetadata>,
    on_valid: impl FnOnce() -> Value,
) -> Result<PipelineData, ShellError> {
    match outcome {
        Utf8StreamOutcome::Valid => Ok(on_valid().into_pipeline_data_with_metadata(metadata)),
        Utf8StreamOutcome::TypeMismatchBinary => Ok(binary_type_error(head, stream_span, metadata)),
        Utf8StreamOutcome::InvalidTaggedString(failure) => {
            Err(failure.into_shell_error(stream_span))
        }
    }
}

fn binary_type_error(
    head: Span,
    src_span: Span,
    metadata: Option<PipelineMetadata>,
) -> PipelineData {
    Value::error(
        ShellError::OnlySupportsThisInputType {
            exp_input_type: "string".into(),
            wrong_type: "binary".into(),
            dst_span: head,
            src_span,
        },
        head,
    )
    .into_pipeline_data_with_metadata(metadata)
}

/// Outcome of streaming a [`ByteStream`] as UTF-8 after draining to EOF and waiting on any child.
pub(super) enum Utf8StreamOutcome {
    /// Stream was fully decoded as valid UTF-8 and consumed by `on_chunk`.
    Valid,
    /// Stream was rejected as binary or failed UTF-8 decoding with an `OnlySupportsThisInputType`
    /// error that legacy `PipelineData::map` returned as `Value::Error` with metadata.
    TypeMismatchBinary,
    /// Stream was tagged `ByteStreamType::String` and contained invalid UTF-8; legacy
    /// `ByteStream::into_value()` returned this as a direct `Err(ShellError::NonUtf8Custom)`.
    InvalidTaggedString(Utf8Failure),
}

/// Stream a [`ByteStream`] as validated UTF-8 chunks, preserving legacy `ByteStream::into_value()`
/// error precedence, child waiting, and trailing-newline trimming.
///
/// - When `allow_binary` is `false` (`str length`), `ByteStreamType::Binary` drains to EOF,
///   waits on any child process, and returns [`Utf8StreamOutcome::TypeMismatchBinary`].
/// - When `allow_binary` is `true` (`str stats`), `ByteStreamType::Binary` is UTF-8 decoded
///   with trailing-newline trimming disabled (matching `Value::Binary::coerce_into_string`).
/// - On malformed UTF-8, draining continues to EOF and `child.wait()?` runs first so I/O,
///   signal, stdin-feed, and non-zero exit errors always take precedence.
pub(super) fn stream_utf8_chunks(
    stream: ByteStream,
    allow_binary: bool,
    mut on_chunk: impl FnMut(&str),
) -> Result<Utf8StreamOutcome, ShellError> {
    let stream_type = stream.type_();

    if stream_type == ByteStreamType::Binary && !allow_binary {
        // Drain to EOF and wait on any child process before reporting type mismatch.
        stream.write_to(io::sink())?;
        return Ok(Utf8StreamOutcome::TypeMismatchBinary);
    }

    // Legacy `into_value()` trims one trailing `\n` or `\r\n` on external streams only when
    // decoded as `Value::String` (i.e. `String` or `Unknown`), never for `ByteStreamType::Binary`.
    let trim_trailing_newline =
        stream_type != ByteStreamType::Binary && stream.source().is_external();

    let mut validator = Utf8Validator::new();
    let mut pending_nl = PendingNewline::None;

    stream.write_to(ChunkWriter(|bytes: &[u8]| {
        validator.feed(bytes, |valid| {
            if trim_trailing_newline {
                emit_with_trim(&mut pending_nl, valid, &mut on_chunk);
            } else {
                on_chunk(valid);
            }
        });
    }))?;

    match validator.finish() {
        Ok(()) => {
            if trim_trailing_newline && pending_nl == PendingNewline::Cr {
                on_chunk("\r");
            }
            Ok(Utf8StreamOutcome::Valid)
        }
        Err(failure) => match stream_type {
            ByteStreamType::String => Ok(Utf8StreamOutcome::InvalidTaggedString(failure)),
            ByteStreamType::Unknown | ByteStreamType::Binary => {
                Ok(Utf8StreamOutcome::TypeMismatchBinary)
            }
        },
    }
}

#[cfg(test)]
pub(super) struct ChunkedReader {
    pub(super) data: Vec<u8>,
    pub(super) pos: usize,
    pub(super) chunk_size: usize,
}

#[cfg(test)]
impl io::Read for ChunkedReader {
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

#[cfg(test)]
pub(super) struct SplitReader {
    pub(super) data: Vec<u8>,
    pub(super) split_at: usize,
    pub(super) stage: u8,
}

#[cfg(test)]
impl io::Read for SplitReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let slice = match self.stage {
            0 => {
                self.stage = 1;
                &self.data[..self.split_at]
            }
            1 => {
                self.stage = 2;
                &self.data[self.split_at..]
            }
            _ => return Ok(0),
        };
        if slice.is_empty() {
            return self.read(buf);
        }
        let n = buf.len().min(slice.len());
        buf[..n].copy_from_slice(&slice[..n]);
        if n < slice.len() {
            // Rewind split boundary if caller buffer was smaller than the slice.
            if self.stage == 1 {
                self.data.drain(..n);
                self.split_at -= n;
                self.stage = 0;
            } else {
                self.split_at += n;
                self.stage = 1;
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
pub(super) struct AlternatingChunkReader {
    pub(super) data: Vec<u8>,
    pub(super) pos: usize,
    pub(super) sizes: Vec<usize>,
    pub(super) idx: usize,
}

#[cfg(test)]
impl io::Read for AlternatingChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rem = self.data.len().saturating_sub(self.pos);
        if rem == 0 {
            return Ok(0);
        }
        let chunk_size = self.sizes[self.idx % self.sizes.len()].max(1);
        self.idx += 1;
        let n = buf.len().min(chunk_size).min(rem);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
pub(super) struct Xorshift64(u64);

#[cfg(test)]
impl Xorshift64 {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub(super) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub(super) fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[cfg(test)]
pub(super) const FUZZ_TOKENS: &[&str] = &[
    "a", "A", "b", "B", "s", "S", "i", "I", "f", "F", "k", "K", "\n", "\r", "\r\n", "ß", "ẞ", "İ",
    "ı", "Σ", "σ", "ς", "ﬁ", "ﬃ", "ﬆ", "K", "ſ", "ΐ", "Ω", "µ", "é", "É", "😀", "🇯🇵", "\u{0301}",
    "\u{0307}",
];

#[cfg(test)]
pub(super) fn random_unicode_string(rng: &mut Xorshift64, max_tokens: usize) -> String {
    let count = rng.next_usize(max_tokens + 1);
    let mut s = String::new();
    for _ in 0..count {
        s.push_str(FUZZ_TOKENS[rng.next_usize(FUZZ_TOKENS.len())]);
    }
    s
}

/// The signature `stream_starts_with`, `stream_ends_with` and `stream_contains` share.
#[cfg(test)]
pub(super) type StreamPredicateFn =
    fn(ByteStream, Option<PipelineMetadata>, &str, bool, Span) -> Result<PipelineData, ShellError>;

/// Runs `predicate` on `reader` as a String stream and returns its bool.
#[cfg(test)]
pub(super) fn run_stream_predicate(
    predicate: StreamPredicateFn,
    reader: impl io::Read + Send + 'static,
    pattern: &str,
    case_insensitive: bool,
) -> bool {
    let span = Span::test_data();
    let stream = ByteStream::read(
        reader,
        span,
        nu_protocol::Signals::empty(),
        ByteStreamType::String,
    );
    let out = predicate(stream, None, pattern, case_insensitive, span)
        .expect("stream predicate should succeed");
    match out.into_value(span).expect("value should not error") {
        Value::Bool { val, .. } => val,
        other => panic!("expected bool, got {other:?}"),
    }
}

/// Checks `predicate` against `reference` on each `(haystack, pattern)`, with and without `-i`,
/// for several chunk sizes and every two-way byte split.
#[cfg(test)]
pub(super) fn check_chunks_and_splits(
    predicate: StreamPredicateFn,
    reference: fn(&str, &str, bool) -> bool,
    cases: &[(&str, &str)],
) {
    for &(haystack, pattern) in cases {
        for case_insensitive in [false, true] {
            let expected = reference(haystack, pattern, case_insensitive);
            for chunk_size in [1, 2, 3, 7, 13, 64] {
                let actual = run_stream_predicate(
                    predicate,
                    ChunkedReader {
                        data: haystack.as_bytes().to_vec(),
                        pos: 0,
                        chunk_size,
                    },
                    pattern,
                    case_insensitive,
                );
                assert_eq!(
                    actual, expected,
                    "chunk mismatch: haystack={haystack:?} pattern={pattern:?} ci={case_insensitive} chunk={chunk_size}"
                );
            }

            let bytes = haystack.as_bytes();
            for split_at in 0..=bytes.len() {
                let actual = run_stream_predicate(
                    predicate,
                    SplitReader {
                        data: bytes.to_vec(),
                        split_at,
                        stage: 0,
                    },
                    pattern,
                    case_insensitive,
                );
                assert_eq!(
                    actual, expected,
                    "split mismatch: haystack={haystack:?} pattern={pattern:?} ci={case_insensitive} split_at={split_at}"
                );
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::{DataSource, Signals};
    use std::sync::{Arc, atomic::AtomicBool};

    type RefPredicateFn = fn(&str, &str) -> bool;

    const STREAM_PREDICATES: [(&str, StreamPredicateFn, RefPredicateFn); 3] = [
        ("starts_with", starts_with::stream_starts_with, |s, p| {
            s.starts_with(p)
        }),
        ("ends_with", ends_with::stream_ends_with, |s, p| {
            s.ends_with(p)
        }),
        ("contains", contains::stream_contains, |s, p| s.contains(p)),
    ];

    fn trim_end_newline_ref(s: &str) -> &str {
        s.strip_suffix("\r\n")
            .or_else(|| s.strip_suffix('\n'))
            .unwrap_or(s)
    }

    #[test]
    fn stream_utf8_chunks_preserves_utf8_across_chunk_sizes() {
        let samples = [
            "",
            "\n",
            "\r\n",
            "\r",
            "hello",
            "hello\n",
            "hello\r\n",
            "hello\r",
            "hello\r\r\n",
            "hello\n\n",
            "a\r\n\r\n",
            "🇯🇵ほげé😀\r\n",
            "🇯🇵ほげé😀\r\nnext\r",
        ];

        for sample in samples {
            for chunk_size in [1, 2, 3, 7, 13, 64] {
                let reader = ChunkedReader {
                    data: sample.as_bytes().to_vec(),
                    pos: 0,
                    chunk_size,
                };
                let stream = ByteStream::read(
                    reader,
                    Span::test_data(),
                    Signals::empty(),
                    ByteStreamType::String,
                );
                let mut collected = String::new();
                let outcome = stream_utf8_chunks(stream, false, |s| collected.push_str(s)).unwrap();
                assert!(matches!(outcome, Utf8StreamOutcome::Valid));
                assert_eq!(
                    collected, sample,
                    "mismatch for sample={sample:?} chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn emit_with_trim_strips_one_trailing_newline_across_chunk_sizes() {
        let samples = [
            "",
            "\n",
            "\r\n",
            "\r",
            "hello",
            "hello\n",
            "hello\r\n",
            "hello\r",
            "hello\r\r\n",
            "hello\n\n",
            "a\r\n\r\n",
            "🇯🇵ほげé😀\r\n",
            "🇯🇵ほげé😀\r\nnext\r",
        ];

        for sample in samples {
            let expected = trim_end_newline_ref(sample);
            for chunk_size in [1, 2, 3, 7, 13, 64] {
                let mut validator = Utf8Validator::new();
                let mut pending = PendingNewline::None;
                let mut collected = String::new();
                for bytes in sample.as_bytes().chunks(chunk_size) {
                    validator.feed(bytes, |valid| {
                        emit_with_trim(&mut pending, valid, &mut |s| collected.push_str(s));
                    });
                }
                validator.finish().unwrap();
                if pending == PendingNewline::Cr {
                    collected.push('\r');
                }
                assert_eq!(
                    collected, expected,
                    "trim mismatch for sample={sample:?} chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn stream_utf8_chunks_matches_std_utf8_error_diagnostics() {
        let invalid_cases: &[&[u8]] = &[
            &[0xFF],
            &[0xFF, b'a', b'b'],
            &[b'a', 0xFF, b'b'],
            &[b'a', b'b', 0xFF],
            &[0xC0, 0xAF],             // overlong 2-byte sequence
            &[b'a', 0xE0, 0x80, 0xAF], // overlong 3-byte sequence split across chunks
            &[b'a', 0xC3, 0xA9, 0xFF], // valid 2-byte char followed by invalid byte
            &[0xC3],                   // truncated 2-byte sequence
            &[b'a', 0xE2, 0x82],       // truncated 3-byte sequence
            &[b'a', 0xF0, 0x9F, 0x98], // truncated 4-byte sequence
        ];

        for bad in invalid_cases {
            let std_err = String::from_utf8(bad.to_vec()).unwrap_err();
            let expected_msg = std_err.to_string();
            for chunk_size in [1, 2, 3, 7, 64] {
                let reader = ChunkedReader {
                    data: bad.to_vec(),
                    pos: 0,
                    chunk_size,
                };
                let stream = ByteStream::read(
                    reader,
                    Span::test_data(),
                    Signals::empty(),
                    ByteStreamType::String,
                );
                let outcome = stream_utf8_chunks(stream, false, |_| ()).unwrap();
                let Utf8StreamOutcome::InvalidTaggedString(failure) = outcome else {
                    panic!("expected InvalidTaggedString");
                };
                let ShellError::NonUtf8Custom { msg, .. } =
                    failure.into_shell_error(Span::test_data())
                else {
                    panic!("expected NonUtf8Custom");
                };
                assert_eq!(
                    msg, expected_msg,
                    "diagnostic mismatch for {bad:?} chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn line_buffer_preserves_text_and_splits_only_after_lf() {
        let samples = [
            "",
            "hello",
            "hello\n",
            "a\r\nb\r\nc",
            "a\r\nb\r\n",
            "\n\n\r\n",
        ];

        for sample in samples {
            for chunk_size in [1, 2, 3, 7] {
                let mut buf = LineBuffer::default();
                let mut reassembled = String::new();
                let mut pos = 0;
                while pos < sample.len() {
                    let mut end = (pos + chunk_size).min(sample.len());
                    while !sample.is_char_boundary(end) {
                        end += 1;
                    }
                    buf.push(&sample[pos..end], |lines| {
                        assert!(lines.ends_with('\n'));
                        reassembled.push_str(lines);
                    });
                    pos = end;
                }
                buf.finish(|rest| {
                    assert!(!rest.is_empty());
                    assert!(!rest.ends_with('\n'));
                    reassembled.push_str(rest);
                });
                assert_eq!(reassembled, sample);
            }
        }
    }

    #[test]
    fn to_folded_case_homomorphism_and_invariants_across_tricky_unicode() {
        let scalars: &[char] = &[
            'a', 'A', 'z', 'Z', '0', '\n', '\r', 'İ', 'ı', 'ß', 'ẞ', 'Σ', 'σ', 'ς', 'ﬁ', 'ﬃ', 'ﬆ',
            'K', 'ſ', 'ΐ', 'Ω', 'µ', '😀', '\u{0301}', '\u{0307}', '\u{0308}', '\u{0345}',
        ];

        // Every tricky scalar folds to at least 1 UTF-8 byte, and folding commutes with concatenation.
        for &a in scalars {
            let sa = a.to_string();
            let fa = sa.to_folded_case();
            assert!(!fa.is_empty(), "empty fold for scalar {a:?}");
            for &b in scalars {
                let sb = b.to_string();
                let fb = sb.to_folded_case();
                let combined = format!("{a}{b}");
                assert_eq!(
                    combined.to_folded_case(),
                    format!("{fa}{fb}"),
                    "homomorphism failed for ({a:?}, {b:?})"
                );
            }
        }

        // Also check multi-scalar sequences split at every char boundary.
        let sample = "İıßẞΣσςﬁﬃﬆKſΐΩµ😀e\u{0301}I\u{0307}";
        let full = sample.to_folded_case();
        for (idx, _) in sample.char_indices() {
            let (left, right) = sample.split_at(idx);
            assert_eq!(
                format!("{}{}", left.to_folded_case(), right.to_folded_case()),
                full,
                "split homomorphism failed at byte {idx}"
            );
        }
    }

    #[test]
    fn stream_predicates_types_metadata_spans_and_utf8_errors() {
        let src_span = Span::new(10, 20);
        let call_span = Span::new(30, 40);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("unicode.txt".into()),
            content_type: Some("text/plain".into()),
            ..Default::default()
        });

        let invalid_cases: &[(&[u8], &str)] = &[
            (b"hello\xFFworld", "he"),               // invalid UTF-8 after early match
            (b"hello\xFFworld", "world"),            // invalid UTF-8 before matching suffix
            (b"hello\xFFworld", "xyz"),              // invalid UTF-8 after mismatch
            (b"hello\xFFworld", ""),                 // empty pattern on invalid UTF-8
            (&[b'h', b'e', 0xE0, 0x80, 0xAF], "he"), // overlong 3-byte sequence split across chunks
            (&[b'h', b'e', 0xE2, 0x82], "he"),       // truncated 3-byte sequence at EOF
            (&[0xF0, 0x9F, 0x98], ""),               // truncated 4-byte sequence at EOF
        ];

        for (name, predicate, _) in STREAM_PREDICATES {
            // Value::Error(OnlySupportsThisInputType) with preserved metadata and spans.
            let assert_binary_error = |out: PipelineData| {
                assert_eq!(out.metadata_ref(), md.as_ref(), "{name}");
                match out {
                    PipelineData::Value(Value::Error { error, .. }, _) => {
                        assert!(
                            matches!(
                                *error,
                                ShellError::OnlySupportsThisInputType {
                                    ref exp_input_type,
                                    ref wrong_type,
                                    dst_span,
                                    src_span: s,
                                } if exp_input_type == "string"
                                    && wrong_type == "binary"
                                    && dst_span == call_span
                                    && s == src_span
                            ),
                            "{name}: unexpected error {error:?}"
                        );
                    }
                    other => panic!("{name}: expected Value::Error, got {other:?}"),
                }
            };

            for (payload, pat) in [
                (b"hello".as_slice(), "he"),
                (b"hello".as_slice(), ""),
                (b"\xFFrest".as_slice(), "re"),
            ] {
                let bin = ByteStream::read(
                    io::Cursor::new(payload.to_vec()),
                    src_span,
                    Signals::empty(),
                    ByteStreamType::Binary,
                );
                assert_binary_error(predicate(bin, md.clone(), pat, false, call_span).unwrap());
            }

            // Valid String and Unknown streams preserve metadata and use call_span.
            for stream_type in [ByteStreamType::String, ByteStreamType::Unknown] {
                for (input, pat, ci, expected) in [
                    ("", "", false, true),
                    ("", "", true, true),
                    ("🇯🇵ほげ\r\n", "", false, true),
                    ("Straße", "strasse", true, true),
                    ("Straße", "strasse", false, false),
                    ("abc", "xyz", false, false),
                ] {
                    let s = ByteStream::read(
                        io::Cursor::new(input.as_bytes().to_vec()),
                        src_span,
                        Signals::empty(),
                        stream_type,
                    );
                    let out = predicate(s, md.clone(), pat, ci, call_span).unwrap();
                    assert_eq!(out.metadata_ref(), md.as_ref(), "{name}");
                    let val = out.into_value(call_span).unwrap();
                    assert_eq!(val.span(), call_span, "{name}");
                    assert_eq!(val.as_bool().unwrap(), expected, "{name}");
                }
            }

            // Invalid UTF-8 cases across chunk sizes for Unknown and tagged String streams.
            for &(bad, pat) in invalid_cases {
                let expected_msg = String::from_utf8(bad.to_vec()).unwrap_err().to_string();
                for chunk_size in [1, 2, 3, 64] {
                    let unk = ByteStream::read(
                        ChunkedReader {
                            data: bad.to_vec(),
                            pos: 0,
                            chunk_size,
                        },
                        src_span,
                        Signals::empty(),
                        ByteStreamType::Unknown,
                    );
                    assert_binary_error(predicate(unk, md.clone(), pat, false, call_span).unwrap());

                    let tagged = ByteStream::read(
                        ChunkedReader {
                            data: bad.to_vec(),
                            pos: 0,
                            chunk_size,
                        },
                        src_span,
                        Signals::empty(),
                        ByteStreamType::String,
                    );
                    let err = predicate(tagged, md.clone(), pat, false, call_span).unwrap_err();
                    assert!(
                        matches!(
                            err,
                            ShellError::NonUtf8Custom { span, ref msg }
                                if span == src_span && msg == &expected_msg
                        ),
                        "{name}: unexpected error {err:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn stream_predicates_respects_interrupt_signal() {
        for (name, predicate, _) in STREAM_PREDICATES {
            for pat in ["hello", ""] {
                let interrupted = Arc::new(AtomicBool::new(true));
                let signals = Signals::new(interrupted);
                let stream = ByteStream::read(
                    io::Cursor::new(b"hello world".to_vec()),
                    Span::test_data(),
                    signals.clone(),
                    ByteStreamType::String,
                );
                let err = predicate(stream, None, pat, false, Span::test_data()).unwrap_err();
                assert!(
                    matches!(err, ShellError::Interrupted { .. }),
                    "{name}: expected Interrupted for pat={pat:?}, got {err:?}"
                );
                assert!(signals.interrupted(), "{name}");
            }
        }
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_predicates_child_trimming_and_exit_precedence() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        for (name, predicate, ref_predicate) in STREAM_PREDICATES {
            // Trailing newline trimming on ChildProcess vs non-external Read.
            for (payload, pattern) in [
                ("\n", "\n"),
                ("\r\n", "\r\n"),
                ("\r\n", "\r"),
                ("\r", "\r"),
                ("\n\n", "\n"),
                ("\n\n", "\n\n"),
                ("\r\r\n", "\r"),
                ("\r\r\n", "\r\r"),
                ("hello\n", "hello"),
                ("hello\r\n", "hello"),
                ("hello\r", "hello\r"),
                ("a\nb\n", "\n"),
            ] {
                let expected_child = ref_predicate(trim_end_newline_ref(payload), pattern);
                let expected_read = ref_predicate(payload, pattern);

                let (reader, mut writer) = os_pipe::pipe().unwrap();
                writer.write_all(payload.as_bytes()).unwrap();
                drop(writer);
                let (tx, rx) = mpsc::channel();
                tx.send(Ok(ExitStatus::Exited(0))).unwrap();
                let child = ChildProcess::from_raw(Some(reader), None, Some(rx), Span::test_data());
                let stream = ByteStream::new(
                    ByteStreamSource::Child(Box::new(child)),
                    Span::test_data(),
                    Signals::empty(),
                    ByteStreamType::Unknown,
                );
                let val = predicate(stream, None, pattern, false, Span::test_data())
                    .unwrap()
                    .into_value(Span::test_data())
                    .unwrap()
                    .as_bool()
                    .unwrap();
                assert_eq!(
                    val, expected_child,
                    "{name}: child trim mismatch for payload={payload:?} pattern={pattern:?}"
                );

                let read_stream = ByteStream::read(
                    io::Cursor::new(payload.as_bytes().to_vec()),
                    Span::test_data(),
                    Signals::empty(),
                    ByteStreamType::Unknown,
                );
                let read_val = predicate(read_stream, None, pattern, false, Span::test_data())
                    .unwrap()
                    .into_value(Span::test_data())
                    .unwrap()
                    .as_bool()
                    .unwrap();
                assert_eq!(
                    read_val, expected_read,
                    "{name}: read trim mismatch for payload={payload:?} pattern={pattern:?}"
                );
            }

            // Non-zero exit code takes precedence over early match, mismatch, invalid UTF-8, Binary, and empty pattern.
            for (payload, ty, pat) in [
                (b"hello".as_slice(), ByteStreamType::Unknown, "he"),
                (b"hello".as_slice(), ByteStreamType::Unknown, "xyz"),
                (b"hello".as_slice(), ByteStreamType::Unknown, ""),
                (b"hello".as_slice(), ByteStreamType::Binary, "he"),
                (b"hello".as_slice(), ByteStreamType::Binary, ""),
                (b"he\xFFrest".as_slice(), ByteStreamType::String, "he"),
                (b"he\xFFrest".as_slice(), ByteStreamType::Unknown, "he"),
                (b"\xFFrest".as_slice(), ByteStreamType::String, ""),
            ] {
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
                let err = predicate(stream, None, pat, false, Span::test_data()).unwrap_err();
                assert!(
                    matches!(err, ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7),
                    "{name}: expected NonZeroExitCode(7), got {err:?}"
                );
            }
        }
    }
}
