mod chars;
mod column;
mod command;
mod list;
mod row;
mod words;

pub use chars::SplitChars;
pub use column::SplitColumn;
pub use command::Split;
pub use list::SubCommand as SplitList;
pub use row::SplitRow;
pub use words::SplitWords;

use crate::strings::str_::{
    PendingNewline, Utf8StreamOutcome, Utf8Validator, binary_type_error, emit_with_trim,
    stream_utf8_chunks,
};
use nu_protocol::{
    ByteStream, ByteStreamType, ShellError, Span, Value, byte_stream::Reader as ByteStreamReader,
    shell_error::bridge::ShellErrorBridge,
};
#[cfg(feature = "os")]
use nu_protocol::{
    ByteStreamSource,
    process::{ExitStatusGuard, check_exit_status_future},
};
use std::io::{self, Read};

/// Decodes a [`ByteStream`] as UTF-8 text one chunk at a time.
///
/// Trims one trailing `\n` or `\r\n` from external streams, and checks the exit status of a child
/// process at the end of the stream.
struct TextReader {
    reader: Option<ByteStreamReader>,
    #[cfg(feature = "os")]
    exit_status: Option<ExitStatusGuard>,
    stream_type: ByteStreamType,
    trim_trailing_newline: bool,
    src_span: Span,
    call_span: Span,
    validator: Utf8Validator,
    pending_nl: PendingNewline,
}

impl TextReader {
    fn new(stream: ByteStream, call_span: Span) -> Self {
        Self {
            #[cfg(feature = "os")]
            exit_status: match stream.source() {
                ByteStreamSource::Child(child) => Some(
                    ExitStatusGuard::new(
                        child.clone_exit_status_future(),
                        child.clone_ignore_error(),
                    )
                    .with_span(child.span()),
                ),
                _ => None,
            },
            stream_type: stream.type_(),
            trim_trailing_newline: stream.source().is_external(),
            src_span: stream.span(),
            call_span,
            validator: Utf8Validator::new(),
            pending_nl: PendingNewline::None,
            reader: stream.reader(),
        }
    }

    /// Appends the next chunk to `text`. Returns `false` at the end of the stream.
    ///
    /// A failed child process takes precedence over invalid UTF-8.
    fn read_into(&mut self, text: &mut String) -> Result<bool, Value> {
        let mut buf = [0u8; 8192];
        let read = match self.reader.as_mut() {
            Some(reader) => loop {
                match reader.read(&mut buf) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    other => break other,
                }
            },
            None => Ok(0),
        }
        .map_err(|err| Value::error(ShellErrorBridge::unpack(err, self.src_span), self.src_span))?;

        if read > 0 {
            let trim = self.trim_trailing_newline;
            let pending_nl = &mut self.pending_nl;
            self.validator.feed(&buf[..read], |valid| {
                if trim {
                    emit_with_trim(pending_nl, valid, &mut |s| text.push_str(s));
                } else {
                    text.push_str(valid);
                }
            });
            return Ok(true);
        }

        self.reader = None;
        #[cfg(feature = "os")]
        if let Some(status) = self.exit_status.take() {
            check_exit_status_future(vec![Some(status)])
                .map_err(|err| Value::error(err, self.src_span))?;
        }
        std::mem::take(&mut self.validator)
            .finish()
            .map_err(|failure| match self.stream_type {
                ByteStreamType::String => {
                    Value::error(failure.into_shell_error(self.src_span), self.src_span)
                }
                ByteStreamType::Unknown | ByteStreamType::Binary => {
                    binary_type_error(self.call_span, self.src_span)
                }
            })?;
        if self.trim_trailing_newline && self.pending_nl == PendingNewline::Cr {
            text.push('\r');
            self.pending_nl = PendingNewline::None;
        }
        Ok(false)
    }
}

/// Store the split result compactly until the last read and any child exit have
/// succeeded. A late error must not turn a dense input into millions of Values.
/// Each block records the byte offsets between fields. A field of any size can
/// end a block, so even a single large field needs no special encoding.
#[derive(Default)]
struct SplitFields(Vec<(String, Vec<u16>)>);

impl SplitFields {
    fn push(&mut self, field: &str) {
        if let Some((text, ends)) = self.0.last_mut()
            && let Ok(offset) = u16::try_from(text.len())
            && ends.len() < usize::from(u16::MAX)
        {
            ends.push(offset);
            text.push_str(field);
        } else {
            self.0.push((field.to_owned(), Vec::new()));
        }
    }

    fn into_strings(self) -> impl Iterator<Item = String> {
        self.0.into_iter().flat_map(|(text, ends)| {
            let mut start = 0;
            ends.into_iter()
                .map(usize::from)
                .chain(std::iter::once(text.len()))
                .map(move |end| {
                    let field = text[start..end].to_owned();
                    start = end;
                    field
                })
        })
    }
}

/// Split a byte stream at literal separators without collecting the input string.
/// As in flat_map, discard trailing CR/LF bytes and report invalid UTF-8 as binary.
/// A named column selection can stop retaining fields once all names are used.
fn stream_fields(
    stream: ByteStream,
    separator: &str,
    limit: Option<usize>,
    collapse_empty: bool,
    keep: Option<usize>,
) -> Result<Option<impl Iterator<Item = String> + use<>>, ShellError> {
    let mut remaining = limit.unwrap_or(usize::MAX);
    let mut wanted = keep.unwrap_or(usize::MAX);
    let mut fields = SplitFields::default();
    let mut emit = |s: &str| {
        if wanted == 0 || (collapse_empty && s.is_empty()) {
            return wanted == 0;
        }
        wanted -= 1;
        fields.push(s);
        wanted == 0
    };

    let mut field = String::new();
    let mut end = 0;
    let mut searched = 0usize;
    let mut first = true;
    let mut feed = |chunk: &str, eof: bool| {
        if remaining == 0 {
            return;
        }
        // Keep a possible trailing line ending until more text follows it.
        let text = chunk.trim_end_matches(['\r', '\n']);
        if !text.is_empty() {
            end = field.len() + text.len();
        }
        field.push_str(chunk);
        if remaining == 1 || (!eof && end - searched < separator.len()) {
            return;
        }
        let mut start = 0;
        if separator.is_empty() {
            // Empty separators match at both ends and between code points.
            if first {
                if emit("") {
                    remaining = 0;
                    return;
                }
                first = false;
                remaining -= 1;
            }
            for ch in field[..end].chars().take(remaining - 1) {
                let next = start + ch.len_utf8();
                if emit(&field[start..next]) {
                    remaining = 0;
                    return;
                }
                start = next;
                remaining -= 1;
            }
        } else {
            // A separator can start in the previous chunk. Search only the
            // overlap and new text, batching very short reads for long separators.
            let from = field.ceil_char_boundary(searched.saturating_sub(separator.len() - 1));
            for (offset, _) in field[from..end]
                .match_indices(separator)
                .take(remaining - 1)
            {
                let at = from + offset;
                if emit(&field[start..at]) {
                    remaining = 0;
                    return;
                }
                start = at + separator.len();
                remaining -= 1;
            }
        }
        field.drain(..start);
        end -= start;
        searched = end;
    };

    // flat_map attempts UTF-8 for all byte stream types and checks any child
    // exit status before the output becomes available to downstream commands.
    let outcome = stream_utf8_chunks(stream.with_type(ByteStreamType::Binary), true, |chunk| {
        feed(chunk, false);
    })?;
    if !matches!(outcome, Utf8StreamOutcome::Valid) {
        return Ok(None);
    }
    feed("", true);
    // The final field can hold most of the input with --number. Move it
    // directly into the output instead of copying it through SplitFields.
    field.truncate(end);
    let last = (remaining > 0 && wanted > 0 && (!collapse_empty || !field.is_empty())).then(|| {
        // An earlier field or trailing line endings may have grown the buffer.
        field.shrink_to_fit();
        field
    });
    Ok(Some(fields.into_strings().chain(last)))
}

/// Split `s` given the bounds of the separators in `sep_bounds`.
fn split<I>(s: &str, sep_bounds: I) -> impl Iterator<Item = &str>
where
    I: IntoIterator<Item = (usize, usize)>,
{
    use itertools::Itertools;

    itertools::chain!([(0, 0)], sep_bounds, [(s.len(), 0)])
        .tuple_windows()
        .map(|(a, b)| &s[(a.1)..(b.0)])
}
