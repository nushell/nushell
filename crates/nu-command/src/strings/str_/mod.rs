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
    ByteStream, ByteStreamSource, ByteStreamType, ShellError, Signals, Span,
    shell_error::bridge::ShellErrorBridge,
};
use std::io::{self, Read};
use unicode_segmentation::UnicodeSegmentation;

/// Default chunk size for streaming byte streams.
const STREAM_BUF_SIZE: usize = 32 * 1024;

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

    pub(crate) fn has_failed(&self) -> bool {
        self.failure.is_some()
    }

    /// Feed raw bytes into the validator, invoking `on_valid` for each validated UTF-8 slice.
    pub(crate) fn feed(
        &mut self,
        chunk: &[u8],
        mut on_valid: impl FnMut(&str) -> Result<(), ShellError>,
    ) -> Result<(), ShellError> {
        if self.failure.is_some() || chunk.is_empty() {
            return Ok(());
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
                    on_valid(valid)?;
                    self.consumed = self.consumed.saturating_add(combined_len as u64);
                    self.carry_len = 0;
                    rest = &rest[take..];
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&tmp[..valid_up_to]) {
                            on_valid(valid)?;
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
                        return Ok(());
                    } else {
                        // Still incomplete (combined_len <= 3); wait for more bytes.
                        self.carry[..combined_len].copy_from_slice(&tmp[..combined_len]);
                        self.carry_len = combined_len;
                        return Ok(());
                    }
                }
            }
        }

        if rest.is_empty() {
            return Ok(());
        }

        match std::str::from_utf8(rest) {
            Ok(valid) => {
                on_valid(valid)?;
                self.consumed = self.consumed.saturating_add(rest.len() as u64);
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if let Some(error_len) = err.error_len() {
                    self.failure = Some(Utf8Failure {
                        valid_up_to: self.consumed.saturating_add(valid_up_to as u64),
                        error_len: Some(error_len),
                    });
                    return Ok(());
                }
                if valid_up_to > 0 {
                    if let Ok(valid) = std::str::from_utf8(&rest[..valid_up_to]) {
                        on_valid(valid)?;
                    }
                    self.consumed = self.consumed.saturating_add(valid_up_to as u64);
                }
                let rem = &rest[valid_up_to..];
                self.carry[..rem.len()].copy_from_slice(rem);
                self.carry_len = rem.len();
            }
        }

        Ok(())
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

/// Read all chunks from a [`ByteStream`] to EOF and wait on any child process.
///
/// Always checks both engine and stream signals, retries `ErrorKind::Interrupted`,
/// unpacks `ShellErrorBridge` errors, and calls `child.wait()?` before returning so
/// child exit status and stdin-feed failures are never masked by content errors.
pub(crate) fn for_each_byte_stream_chunk(
    stream: ByteStream,
    signals: &Signals,
    mut on_chunk: impl FnMut(&[u8]) -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    let span = stream.span();
    let stream_signals = stream.signals().clone();

    let mut read_all = |reader: &mut dyn Read| -> Result<(), ShellError> {
        let mut buf = vec![0u8; STREAM_BUF_SIZE];
        loop {
            signals.check(&span)?;
            stream_signals.check(&span)?;
            match reader.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => on_chunk(&buf[..n])?,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(ShellErrorBridge::unpack(err, span)),
            }
        }
    };

    match stream.into_source() {
        ByteStreamSource::Read(mut read) => read_all(&mut read),
        ByteStreamSource::File(mut file) => read_all(&mut file),
        #[cfg(feature = "os")]
        ByteStreamSource::Child(mut child) => {
            if let Some(mut stdout) = child.stdout.take() {
                read_all(&mut stdout)?;
            }
            child.wait()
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

fn emit_with_trim(
    pending: &mut PendingNewline,
    mut chunk: &str,
    on_chunk: &mut impl FnMut(&str) -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    if chunk.is_empty() {
        return Ok(());
    }

    if *pending == PendingNewline::Cr && chunk.starts_with('\n') {
        if chunk.len() == 1 {
            *pending = PendingNewline::CrLf;
            return Ok(());
        }
        on_chunk("\r\n")?;
        *pending = PendingNewline::None;
        chunk = &chunk[1..];
    } else if *pending != PendingNewline::None {
        on_chunk(pending.as_str())?;
        *pending = PendingNewline::None;
    }

    if let Some(prefix) = chunk.strip_suffix("\r\n") {
        if !prefix.is_empty() {
            on_chunk(prefix)?;
        }
        *pending = PendingNewline::CrLf;
    } else if let Some(prefix) = chunk.strip_suffix('\n') {
        if !prefix.is_empty() {
            on_chunk(prefix)?;
        }
        *pending = PendingNewline::Lf;
    } else if let Some(prefix) = chunk.strip_suffix('\r') {
        if !prefix.is_empty() {
            on_chunk(prefix)?;
        }
        *pending = PendingNewline::Cr;
    } else {
        on_chunk(chunk)?;
    }

    Ok(())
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
    /// Consumer callback returned an error (e.g., integer overflow) while draining.
    ConsumerError(ShellError),
}

/// Stream a [`Read`] source as validated UTF-8 chunks in O(1) memory, draining to EOF even after
/// a UTF-8 or consumer error.
#[cfg(test)]
pub(super) fn stream_utf8_reader(
    reader: &mut dyn Read,
    span: Span,
    signals: &Signals,
    stream_signals: &Signals,
    trim_trailing_newline: bool,
    buf_size: usize,
    mut on_chunk: impl FnMut(&str) -> Result<(), ShellError>,
) -> Result<Result<(), Utf8Failure>, ShellError> {
    let chunk_size = buf_size.max(1);
    let mut buf = vec![0u8; chunk_size];
    let mut validator = Utf8Validator::new();
    let mut pending_nl = PendingNewline::None;
    let mut consumer_err: Option<ShellError> = None;

    loop {
        signals.check(&span)?;
        stream_signals.check(&span)?;

        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ShellErrorBridge::unpack(err, span)),
        };

        if validator.has_failed() || consumer_err.is_some() {
            continue;
        }

        if let Err(err) = validator.feed(&buf[..n], |valid| {
            if trim_trailing_newline {
                emit_with_trim(&mut pending_nl, valid, &mut on_chunk)
            } else if !valid.is_empty() {
                on_chunk(valid)
            } else {
                Ok(())
            }
        }) {
            consumer_err = Some(err);
        }
    }

    if let Some(err) = consumer_err {
        return Err(err);
    }

    match validator.finish() {
        Ok(()) => {
            if trim_trailing_newline && pending_nl == PendingNewline::Cr {
                on_chunk("\r")?;
            }
            Ok(Ok(()))
        }
        Err(failure) => Ok(Err(failure)),
    }
}

/// Stream a [`ByteStream`] as validated UTF-8 chunks in O(1) memory, preserving legacy
/// `ByteStream::into_value()` error precedence, child waiting, and trailing-newline trimming.
///
/// - When `allow_binary` is `false` (`str length`), `ByteStreamType::Binary` drains to EOF,
///   waits on any child process, and returns [`Utf8StreamOutcome::TypeMismatchBinary`].
/// - When `allow_binary` is `true` (`str stats`), `ByteStreamType::Binary` is UTF-8 decoded
///   with trailing-newline trimming disabled (matching `Value::Binary::coerce_into_string`).
/// - On malformed UTF-8 or consumer error, draining continues to EOF and `child.wait()?` runs
///   first so I/O, signal, stdin-feed, and non-zero exit errors always take precedence.
pub(super) fn stream_utf8_chunks(
    stream: ByteStream,
    signals: &Signals,
    allow_binary: bool,
    mut on_chunk: impl FnMut(&str) -> Result<(), ShellError>,
) -> Result<Utf8StreamOutcome, ShellError> {
    let stream_type = stream.type_();

    if stream_type == ByteStreamType::Binary && !allow_binary {
        // Drain to EOF and wait on any child process before reporting type mismatch.
        for_each_byte_stream_chunk(stream, signals, |_| Ok(()))?;
        return Ok(Utf8StreamOutcome::TypeMismatchBinary);
    }

    // Legacy `into_value()` trims one trailing `\n` or `\r\n` on external streams only when
    // decoded as `Value::String` (i.e. `String` or `Unknown`), never for `ByteStreamType::Binary`.
    let trim_trailing_newline =
        stream_type != ByteStreamType::Binary && stream.source().is_external();

    let mut validator = Utf8Validator::new();
    let mut pending_nl = PendingNewline::None;
    let mut consumer_err: Option<ShellError> = None;

    for_each_byte_stream_chunk(stream, signals, |bytes| {
        if validator.has_failed() || consumer_err.is_some() {
            return Ok(());
        }
        if let Err(err) = validator.feed(bytes, |valid| {
            if trim_trailing_newline {
                emit_with_trim(&mut pending_nl, valid, &mut on_chunk)
            } else if !valid.is_empty() {
                on_chunk(valid)
            } else {
                Ok(())
            }
        }) {
            consumer_err = Some(err);
        }
        Ok(())
    })?;

    if let Some(err) = consumer_err {
        return Ok(Utf8StreamOutcome::ConsumerError(err));
    }

    match validator.finish() {
        Ok(()) => {
            if trim_trailing_newline
                && pending_nl == PendingNewline::Cr
                && let Err(err) = on_chunk("\r")
            {
                return Ok(Utf8StreamOutcome::ConsumerError(err));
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

/// Evaluate `s.graphemes(true).count()` on a small stack-encoded sequence of up to 5 scalars.
fn count_graphemes_small(chars: &[char]) -> usize {
    let mut buf = [0u8; 24];
    let mut len = 0usize;
    for &c in chars {
        let encoded = c.encode_utf8(&mut buf[len..]);
        len += encoded.len();
    }
    std::str::from_utf8(&buf[..len]).map_or(0, |s| s.graphemes(true).count())
}

fn is_regional_indicator(ch: char) -> bool {
    matches!(ch, '\u{1F1E6}'..='\u{1F1FF}')
}

fn is_gc_extend(ch: char) -> bool {
    count_graphemes_small(&['\u{1F468}', ch, '\u{200D}', '\u{1F468}']) == 1
}

fn is_ext_pic_non_joining(ch: char) -> bool {
    count_graphemes_small(&['\u{1F468}', '\u{200D}', ch]) == 1
}

fn is_incb_consonant_non_joining(ch: char) -> bool {
    count_graphemes_small(&['\u{0915}', '\u{094D}', ch]) == 1
}

fn is_incb_linker(ch: char) -> bool {
    count_graphemes_small(&['\u{0915}', ch, '\u{0915}']) == 1
}

fn is_incb_extend_or_linker(ch: char) -> bool {
    count_graphemes_small(&['\u{0915}', '\u{094D}', ch, '\u{0915}']) == 1
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmojiZwjState {
    None,
    /// Cluster saw Extended_Pictographic followed by 0+ GC_Extend.
    ExtPicExtend,
    /// Cluster saw Extended_Pictographic followed by 0+ GC_Extend then ZWJ.
    ExtPicExtendZwj,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InCbState {
    None,
    /// Cluster saw InCB_Consonant followed by 0+ InCB_Extend (no Linker yet).
    Consonant,
    /// Cluster saw InCB_Consonant followed by 0+ InCB_Extend and >=1 InCB_Linker.
    ConsonantLinker,
}

/// Strictly O(1)-memory, O(n)-time streaming UAX #29 extended grapheme cluster counter.
///
/// Uses `unicode-segmentation` itself on tiny stack-allocated synthetic contexts (<= 4 scalars)
/// to avoid duplicating Unicode property tables while maintaining exact forward state for
/// GB11 (Emoji ZWJ), GB9c (Indic Conjunct Break), GB12/13 (Regional Indicator parity),
/// and an allocation-free ASCII fast path.
pub(super) struct GraphemeCounter {
    count: u64,
    prev: Option<char>,
    ris_odd: bool,
    emoji: EmojiZwjState,
    incb: InCbState,
}

impl GraphemeCounter {
    pub(super) fn new() -> Self {
        Self {
            count: 0,
            prev: None,
            ris_odd: false,
            emoji: EmojiZwjState::None,
            incb: InCbState::None,
        }
    }

    pub(super) fn count(&self) -> u64 {
        self.count
    }

    pub(super) fn is_ascii_clean(&self) -> bool {
        self.prev.is_none_or(|c| c.is_ascii())
    }

    /// Directly advance the counter by `added` clusters after an ASCII segment ending in `last_byte`.
    pub(super) fn push_ascii_known(
        &mut self,
        added: u64,
        last_byte: u8,
        span: Span,
    ) -> Result<(), ShellError> {
        self.count = self
            .count
            .checked_add(added)
            .ok_or_else(|| ShellError::OperatorOverflow {
                msg: "grapheme cluster count exceeds maximum int value".into(),
                span,
                help: None,
            })?;
        self.prev = Some(last_byte as char);
        self.ris_odd = false;
        self.emoji = EmojiZwjState::None;
        self.incb = InCbState::None;
        Ok(())
    }

    pub(super) fn push(&mut self, chunk: &str, span: Span) -> Result<(), ShellError> {
        if chunk.is_empty() {
            return Ok(());
        }

        // Fast path for pure ASCII when the previous scalar (if any) is also ASCII:
        // in ASCII, the only non-breaking pair is `\r\n`.
        if chunk.is_ascii() && self.prev.is_none_or(|c| c.is_ascii()) {
            let bytes = chunk.as_bytes();
            let mut prev_cr = self.prev == Some('\r');
            let mut crlf: u64 = 0;
            for &b in bytes {
                if b == b'\n' && prev_cr {
                    crlf += 1;
                }
                prev_cr = b == b'\r';
            }
            let added = bytes.len() as u64 - crlf;
            if let Some(&last_byte) = bytes.last() {
                self.push_ascii_known(added, last_byte, span)?;
            }
            return Ok(());
        }

        for ch in chunk.chars() {
            self.push_char(ch, span)?;
        }
        Ok(())
    }

    fn push_char(&mut self, ch: char, span: Span) -> Result<(), ShellError> {
        let Some(prev) = self.prev else {
            self.count = self
                .count
                .checked_add(1)
                .ok_or_else(|| ShellError::OperatorOverflow {
                    msg: "grapheme cluster count exceeds maximum int value".into(),
                    span,
                    help: None,
                })?;
            self.prev = Some(ch);
            self.reset_state_for_cluster_start(ch);
            return Ok(());
        };

        if prev.is_ascii() && ch.is_ascii() {
            let has_break = !(prev == '\r' && ch == '\n');
            if has_break {
                self.count =
                    self.count
                        .checked_add(1)
                        .ok_or_else(|| ShellError::OperatorOverflow {
                            msg: "grapheme cluster count exceeds maximum int value".into(),
                            span,
                            help: None,
                        })?;
            }
            self.prev = Some(ch);
            self.ris_odd = false;
            self.emoji = EmojiZwjState::None;
            self.incb = InCbState::None;
            return Ok(());
        }

        let has_break = if is_regional_indicator(prev) {
            if self.ris_odd {
                count_graphemes_small(&[prev, ch]) > 1
            } else {
                count_graphemes_small(&[prev, prev, ch]) > 1
            }
        } else if self.emoji == EmojiZwjState::ExtPicExtendZwj {
            count_graphemes_small(&['\u{1F468}', '\u{200D}', ch]) > 1
        } else if self.incb == InCbState::ConsonantLinker {
            count_graphemes_small(&['\u{0915}', '\u{094D}', prev, ch]) > 1
        } else {
            count_graphemes_small(&[prev, ch]) > 1
        };

        self.prev = Some(ch);

        if has_break {
            self.count = self
                .count
                .checked_add(1)
                .ok_or_else(|| ShellError::OperatorOverflow {
                    msg: "grapheme cluster count exceeds maximum int value".into(),
                    span,
                    help: None,
                })?;
            self.reset_state_for_cluster_start(ch);
            return Ok(());
        }

        if ch.is_ascii() {
            self.ris_odd = false;
            self.emoji = EmojiZwjState::None;
            self.incb = InCbState::None;
            return Ok(());
        }

        self.ris_odd = if is_regional_indicator(ch) {
            !self.ris_odd
        } else {
            false
        };

        let joins_ascii = count_graphemes_small(&['a', ch]) == 1;

        self.emoji = match self.emoji {
            EmojiZwjState::None => {
                if !joins_ascii && is_ext_pic_non_joining(ch) {
                    EmojiZwjState::ExtPicExtend
                } else {
                    EmojiZwjState::None
                }
            }
            EmojiZwjState::ExtPicExtend => {
                if ch == '\u{200D}' {
                    EmojiZwjState::ExtPicExtendZwj
                } else if is_gc_extend(ch) || (!joins_ascii && is_ext_pic_non_joining(ch)) {
                    EmojiZwjState::ExtPicExtend
                } else {
                    EmojiZwjState::None
                }
            }
            EmojiZwjState::ExtPicExtendZwj => {
                if !joins_ascii && is_ext_pic_non_joining(ch) {
                    EmojiZwjState::ExtPicExtend
                } else {
                    EmojiZwjState::None
                }
            }
        };

        self.incb = match self.incb {
            InCbState::None => {
                if !joins_ascii && is_incb_consonant_non_joining(ch) {
                    InCbState::Consonant
                } else {
                    InCbState::None
                }
            }
            InCbState::Consonant => {
                if is_incb_linker(ch) {
                    InCbState::ConsonantLinker
                } else if is_incb_extend_or_linker(ch)
                    || (!joins_ascii && is_incb_consonant_non_joining(ch))
                {
                    InCbState::Consonant
                } else {
                    InCbState::None
                }
            }
            InCbState::ConsonantLinker => {
                if !joins_ascii && is_incb_consonant_non_joining(ch) {
                    InCbState::Consonant
                } else if is_incb_extend_or_linker(ch) {
                    InCbState::ConsonantLinker
                } else {
                    InCbState::None
                }
            }
        };

        Ok(())
    }

    fn reset_state_for_cluster_start(&mut self, ch: char) {
        if ch.is_ascii() {
            self.ris_odd = false;
            self.emoji = EmojiZwjState::None;
            self.incb = InCbState::None;
            return;
        }
        self.ris_odd = is_regional_indicator(ch);
        if self.ris_odd {
            self.emoji = EmojiZwjState::None;
            self.incb = InCbState::None;
            return;
        }
        let joins_ascii = count_graphemes_small(&['a', ch]) == 1;
        if joins_ascii {
            self.emoji = EmojiZwjState::None;
            self.incb = InCbState::None;
        } else {
            self.emoji = if is_ext_pic_non_joining(ch) {
                EmojiZwjState::ExtPicExtend
            } else {
                EmojiZwjState::None
            };
            self.incb = if is_incb_consonant_non_joining(ch) {
                InCbState::Consonant
            } else {
                InCbState::None
            };
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    struct ChunkedReader<'a> {
        data: &'a [u8],
        chunk_size: usize,
    }

    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.data.is_empty() {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk_size).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    fn trim_end_newline_ref(s: &str) -> &str {
        s.strip_suffix("\r\n")
            .or_else(|| s.strip_suffix('\n'))
            .unwrap_or(s)
    }

    #[test]
    fn stream_utf8_reader_preserves_utf8_and_trim_across_chunk_sizes() {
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
            for trim in [false, true] {
                let expected = if trim {
                    trim_end_newline_ref(sample)
                } else {
                    sample
                };
                for chunk_size in [1, 2, 3, 7, 13, 64] {
                    let mut reader = ChunkedReader {
                        data: sample.as_bytes(),
                        chunk_size,
                    };
                    let mut collected = String::new();
                    let status = stream_utf8_reader(
                        &mut reader,
                        Span::test_data(),
                        &Signals::empty(),
                        &Signals::empty(),
                        trim,
                        chunk_size,
                        |s| {
                            collected.push_str(s);
                            Ok(())
                        },
                    )
                    .unwrap();
                    assert!(status.is_ok());
                    assert_eq!(
                        collected, expected,
                        "mismatch for sample={sample:?} trim={trim} chunk_size={chunk_size}"
                    );
                }
            }
        }
    }

    #[test]
    fn stream_utf8_reader_matches_std_utf8_error_diagnostics() {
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
                let mut reader = ChunkedReader {
                    data: bad,
                    chunk_size,
                };
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |_| Ok(()),
                )
                .unwrap();
                let failure = status.unwrap_err();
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
}
