//! Module managing the streaming of raw bytes between pipeline elements
//!
//! This module also handles conversions the [`ShellError`] <-> [`io::Error`](std::io::Error),
//! so remember the usage of [`ShellErrorBridge`] where applicable.
#[cfg(feature = "os")]
use crate::process::{
    ChildPipe, ChildPipeReader, ChildProcess, ExitStatusGuard, check_exit_status_future_ok,
};
use crate::{
    IntRange, PipelineData, ShellError, Signals, Span, Type, Value,
    shell_error::{bridge::ShellErrorBridge, io::IoError},
};
use nu_utils::SplitRead as SplitReadInner;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;
use std::{
    fmt::Debug,
    fs::File,
    io::{self, BufRead, BufReader, Cursor, ErrorKind, Read, Write},
    process::Stdio,
};

/// The source of bytes for a [`ByteStream`].
///
/// Currently, there are only three possibilities:
/// 1. `Read` (any `dyn` type that implements [`Read`])
/// 2. [`File`]
/// 3. [`ChildProcess`]
pub enum ByteStreamSource {
    Read(Box<dyn Read + Send + 'static>),
    File(File),
    #[cfg(feature = "os")]
    Child(Box<ChildProcess>),
}

impl ByteStreamSource {
    fn reader(self) -> Option<SourceReader> {
        match self {
            ByteStreamSource::Read(read) => Some(SourceReader::Read(read)),
            ByteStreamSource::File(file) => Some(SourceReader::File(file)),
            #[cfg(feature = "os")]
            ByteStreamSource::Child(mut child) => {
                child.take_stdout_to_read().map(|stdout| match stdout {
                    ChildPipe::Pipe(pipe) => SourceReader::Pipe(pipe),
                    ChildPipe::Tee(tee) => SourceReader::Read(tee),
                })
            }
        }
    }

    /// Source is a `Child` or `File`, rather than `Read`. Currently affects trimming
    #[cfg(feature = "os")]
    pub fn is_external(&self) -> bool {
        matches!(self, ByteStreamSource::Child(..))
    }

    #[cfg(not(feature = "os"))]
    pub fn is_external(&self) -> bool {
        // without os support we never have externals
        false
    }
}

impl Debug for ByteStreamSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ByteStreamSource::Read(_) => f.debug_tuple("Read").field(&"..").finish(),
            ByteStreamSource::File(file) => f.debug_tuple("File").field(file).finish(),
            #[cfg(feature = "os")]
            ByteStreamSource::Child(child) => f.debug_tuple("Child").field(child).finish(),
        }
    }
}

enum SourceReader {
    Read(Box<dyn Read + Send + 'static>),
    File(File),
    #[cfg(feature = "os")]
    Pipe(ChildPipeReader),
}

impl Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            SourceReader::Read(reader) => reader.read(buf),
            SourceReader::File(file) => file.read(buf),
            #[cfg(feature = "os")]
            SourceReader::Pipe(pipe) => pipe.read(buf),
        }
    }
}

impl Debug for SourceReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceReader::Read(_) => f.debug_tuple("Read").field(&"..").finish(),
            SourceReader::File(file) => f.debug_tuple("File").field(file).finish(),
            #[cfg(feature = "os")]
            SourceReader::Pipe(pipe) => f.debug_tuple("Pipe").field(pipe).finish(),
        }
    }
}

/// Optional type color for [`ByteStream`], which determines type compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ByteStreamType {
    /// Compatible with [`Type::Binary`], and should only be converted to binary, even when the
    /// desired type is unknown.
    Binary,
    /// Compatible with [`Type::String`], and should only be converted to string, even when the
    /// desired type is unknown.
    ///
    /// This does not guarantee valid UTF-8 data, but it is conventionally so. Converting to
    /// `String` still requires validation of the data.
    String,
    /// Unknown whether the stream should contain binary or string data. This usually is the result
    /// of an external stream, e.g. an external command or file.
    #[default]
    Unknown,
}

impl ByteStreamType {
    /// Returns the string that describes the byte stream type - i.e., the same as what `describe`
    /// produces. This can be used in type mismatch error messages.
    pub fn describe(self) -> &'static str {
        match self {
            ByteStreamType::Binary => "binary (stream)",
            ByteStreamType::String => "string (stream)",
            ByteStreamType::Unknown => "byte stream",
        }
    }

    /// Returns true if the type is `Binary` or `Unknown`
    pub fn is_binary_coercible(self) -> bool {
        matches!(self, ByteStreamType::Binary | ByteStreamType::Unknown)
    }

    /// Returns true if the type is `String` or `Unknown`
    pub fn is_string_coercible(self) -> bool {
        matches!(self, ByteStreamType::String | ByteStreamType::Unknown)
    }
}

impl From<ByteStreamType> for Type {
    fn from(value: ByteStreamType) -> Self {
        match value {
            ByteStreamType::Binary => Type::Binary,
            ByteStreamType::String => Type::String,
            ByteStreamType::Unknown => Type::Any,
        }
    }
}

/// A potentially infinite, interruptible stream of bytes.
///
/// To create a [`ByteStream`], you can use any of the following methods:
/// - [`read`](ByteStream::read): takes any type that implements [`Read`].
/// - [`file`](ByteStream::file): takes a [`File`].
/// - [`from_iter`](ByteStream::from_iter): takes an [`Iterator`] whose items implement `AsRef<[u8]>`.
/// - [`from_result_iter`](ByteStream::from_result_iter): same as [`from_iter`](ByteStream::from_iter),
///   but each item is a `Result<T, ShellError>`.
/// - [`from_fn`](ByteStream::from_fn): uses a generator function to fill a buffer whenever it is
///   empty. This has high performance because it doesn't need to allocate for each chunk of data,
///   and can just reuse the same buffer.
///
/// Byte streams have a [type](.type_()) which is used to preserve type compatibility when they
/// are the result of an internal command. It is important that this be set to the correct value.
/// [`Unknown`](ByteStreamType::Unknown) is used only for external sources where the type can not
/// be inherently determined, and having it automatically act as a string or binary depending on
/// whether it parses as UTF-8 or not is desirable.
///
/// The data of a [`ByteStream`] can be accessed using one of the following methods:
/// - [`reader`](ByteStream::reader): returns a [`Read`]-able type to get the raw bytes in the stream.
/// - [`lines`](ByteStream::lines): splits the bytes on lines and returns an [`Iterator`]
///   where each item is a `Result<String, ShellError>`.
/// - [`chunks`](ByteStream::chunks): returns an [`Iterator`] of [`Value`]s where each value is
///   either a string or binary.
///   Try not to use this method if possible. Rather, please use [`reader`](ByteStream::reader)
///   (or [`lines`](ByteStream::lines) if it matches the situation).
///
/// Additionally, there are few methods to collect a [`ByteStream`] into memory:
/// - [`into_bytes`](ByteStream::into_bytes): collects all bytes into a [`Vec<u8>`].
/// - [`into_string`](ByteStream::into_string): collects all bytes into a [`String`], erroring if utf-8 decoding failed.
/// - [`into_value`](ByteStream::into_value): collects all bytes into a value typed appropriately
///   for the [type](.type_()) of this stream. If the type is [`Unknown`](ByteStreamType::Unknown),
///   it will produce a string value if the data is valid UTF-8, or a binary value otherwise.
///
/// There are also a few other methods to consume all the data of a [`ByteStream`]:
/// - [`drain`](ByteStream::drain): consumes all bytes and outputs nothing.
/// - [`write_to`](ByteStream::write_to): writes all bytes to the given [`Write`] destination.
/// - [`print`](ByteStream::print): a convenience wrapper around [`write_to`](ByteStream::write_to).
///   It prints all bytes to stdout or stderr.
///
/// Internally, [`ByteStream`]s currently come in three flavors according to [`ByteStreamSource`].
/// See its documentation for more information.
#[derive(Debug)]
pub struct ByteStream {
    stream: ByteStreamSource,
    span: Span,
    signals: Signals,
    type_: ByteStreamType,
    /// Keep explicitly formatted text literal when collected or read in chunks.
    pub(super) preformatted: bool,
    known_size: Option<u64>,
    caller_spans: Vec<Span>,
}

impl ByteStream {
    /// Create a new [`ByteStream`] from a [`ByteStreamSource`].
    pub fn new(
        stream: ByteStreamSource,
        span: Span,
        signals: Signals,
        type_: ByteStreamType,
    ) -> Self {
        Self {
            stream,
            span,
            signals,
            type_,
            preformatted: false,
            known_size: None,
            caller_spans: vec![],
        }
    }

    /// Push a caller [`Span`] to the bytestream, it's useful to construct a backtrace.
    pub fn push_caller_span(&mut self, span: Span) {
        if span != self.span {
            self.caller_spans.push(span)
        }
    }

    /// Get all caller [`Span`], it's useful to construct a backtrace.
    pub fn get_caller_spans(&self) -> &Vec<Span> {
        &self.caller_spans
    }

    /// Create a [`ByteStream`] from an arbitrary reader. The type must be provided.
    pub fn read(
        reader: impl Read + Send + 'static,
        span: Span,
        signals: Signals,
        type_: ByteStreamType,
    ) -> Self {
        Self::new(
            ByteStreamSource::Read(Box::new(reader)),
            span,
            signals,
            type_,
        )
    }

    pub fn skip(self, span: Span, n: u64) -> Result<Self, ShellError> {
        let known_size = self.known_size.map(|len| len.saturating_sub(n));
        if let Some(mut reader) = self.reader() {
            // Copy the number of skipped bytes into the sink before proceeding
            io::copy(&mut (&mut reader).take(n), &mut io::sink())
                .map_err(|err| IoError::new(err, span, None))?;
            Ok(
                ByteStream::read(reader, span, Signals::empty(), ByteStreamType::Binary)
                    .with_known_size(known_size),
            )
        } else {
            Err(ShellError::TypeMismatch {
                err_message: "expected readable stream".into(),
                span,
            })
        }
    }

    pub fn take(self, span: Span, n: u64) -> Result<Self, ShellError> {
        let known_size = self.known_size.map(|s| s.min(n));
        if let Some(reader) = self.reader() {
            Ok(ByteStream::read(
                reader.take(n),
                span,
                Signals::empty(),
                ByteStreamType::Binary,
            )
            .with_known_size(known_size))
        } else {
            Err(ShellError::TypeMismatch {
                err_message: "expected readable stream".into(),
                span,
            })
        }
    }

    /// The bytes `range` selects, as [`IntRange::slice_window`] picks them, as a stream.
    pub fn slice(
        self,
        val_span: Span,
        call_span: Span,
        range: IntRange,
    ) -> Result<Self, ShellError> {
        let len = match self.known_size {
            Some(len) => usize::try_from(len).unwrap_or(usize::MAX),
            None if range.is_relative() => {
                return Err(ShellError::RelativeRangeOnInfiniteStream { span: call_span });
            }
            // Without negative ends, the window doesn't depend on the length.
            None => usize::MAX,
        };
        let window = range.slice_window(len);
        let stream = self
            .skip(val_span, window.span.start as u64)?
            .take(val_span, window.span.len() as u64)?;
        if window.is_contiguous() {
            Ok(stream)
        } else {
            // Keep the bytes the window selects, counting positions from the input's start.
            let known_size = stream
                .known_size
                .map(|size| size.div_ceil(window.step as u64));
            let Some(mut reader) = stream.reader() else {
                return Err(ShellError::TypeMismatch {
                    err_message: "expected readable stream".into(),
                    span: val_span,
                });
            };
            let mut position = window.span.start;
            let mut chunk = vec![0; 8192];
            Ok(Self::from_fn(
                val_span,
                Signals::empty(),
                ByteStreamType::Binary,
                move |buf| {
                    let read = reader
                        .read(&mut chunk)
                        .map_err(|err| IoError::new(err, val_span, None))?;
                    let first = position;
                    buf.extend(
                        chunk[..read]
                            .iter()
                            .enumerate()
                            .filter(|(offset, _)| window.contains(first + offset))
                            .map(|(_, byte)| byte),
                    );
                    position += read;
                    Ok(read > 0)
                },
            )
            .with_known_size(known_size))
        }
    }

    /// Create a [`ByteStream`] from a string. The type of the stream is always `String`.
    pub fn read_string(string: String, span: Span, signals: Signals) -> Self {
        let len = string.len();
        ByteStream::read(
            Cursor::new(string.into_bytes()),
            span,
            signals,
            ByteStreamType::String,
        )
        .with_known_size(Some(len as u64))
    }

    /// Create a [`ByteStream`] from binary data. The type of the stream is always `Binary`.
    pub fn read_binary<T>(bytes: T, span: Span, signals: Signals) -> Self
    where
        T: AsRef<[u8]> + Send + 'static,
    {
        let len = bytes.as_ref().len();
        ByteStream::read(Cursor::new(bytes), span, signals, ByteStreamType::Binary)
            .with_known_size(Some(len as u64))
    }

    /// Create a [`ByteStream`] from a file.
    ///
    /// The type is implicitly `Unknown`, as it's not typically known whether files will
    /// return text or binary.
    pub fn file(file: File, span: Span, signals: Signals) -> Self {
        Self::new(
            ByteStreamSource::File(file),
            span,
            signals,
            ByteStreamType::Unknown,
        )
    }

    /// Create a [`ByteStream`] from a child process's stdout and stderr.
    ///
    /// The type is implicitly `Unknown`, as it's not typically known whether child processes will
    /// return text or binary.
    #[cfg(feature = "os")]
    pub fn child(child: ChildProcess, span: Span) -> Self {
        Self::new(
            ByteStreamSource::Child(Box::new(child)),
            span,
            Signals::empty(),
            ByteStreamType::Unknown,
        )
    }

    /// Create a [`ByteStream`] that reads from stdin.
    ///
    /// The type is implicitly `Unknown`, as it's not typically known whether stdin is text or
    /// binary.
    #[cfg(feature = "os")]
    pub fn stdin(span: Span) -> Result<Self, ShellError> {
        let stdin = os_pipe::dup_stdin().map_err(|err| IoError::new(err, span, None))?;
        let source = ByteStreamSource::File(convert_file(stdin));
        Ok(Self::new(
            source,
            span,
            Signals::empty(),
            ByteStreamType::Unknown,
        ))
    }

    #[cfg(not(feature = "os"))]
    pub fn stdin(span: Span) -> Result<Self, ShellError> {
        Err(ShellError::DisabledOsSupport {
            msg: "Stdin is not supported".to_string(),
            span,
        })
    }

    /// Create a [`ByteStream`] from a generator function that writes data to the given buffer
    /// when called, and returns `Ok(false)` on end of stream.
    pub fn from_fn(
        span: Span,
        signals: Signals,
        type_: ByteStreamType,
        generator: impl FnMut(&mut Vec<u8>) -> Result<bool, ShellError> + Send + 'static,
    ) -> Self {
        Self::read(
            ReadGenerator {
                buffer: Cursor::new(Vec::new()),
                generator,
            },
            span,
            signals,
            type_,
        )
    }

    /// End the stream at its first error, like a `try` block ends at an error.
    ///
    /// The bytes before the error are kept. `exit` and Ctrl-C aren't held back.
    ///
    /// This only covers a [`ByteStreamSource::Read`]: files and externals can be handed to another
    /// process as they are, without reading them here.
    pub fn end_at_error(mut self) -> Self {
        if let ByteStreamSource::Read(reader) = self.stream {
            self.stream = ByteStreamSource::Read(Box::new(EndAtErrorReader {
                reader: Some(reader),
            }));
        }
        self
    }

    /// Whether collected text should be printed literally.
    pub fn is_preformatted(&self) -> bool {
        self.preformatted
    }

    /// Preserve the display hint when forwarding the same bytes, e.g. in tee.
    pub fn with_format_hint(mut self, preformatted: bool) -> Self {
        self.preformatted = preformatted;
        self
    }

    pub fn with_type(mut self, type_: ByteStreamType) -> Self {
        self.type_ = type_;
        self
    }

    /// Create a new [`ByteStream`] from an [`Iterator`] of bytes slices.
    ///
    /// The returned [`ByteStream`] will have a [`ByteStreamSource`] of `Read`.
    pub fn from_iter<I>(iter: I, span: Span, signals: Signals, type_: ByteStreamType) -> Self
    where
        I: IntoIterator,
        I::IntoIter: Send + 'static,
        I::Item: AsRef<[u8]> + Default + Send + 'static,
    {
        let iter = iter.into_iter();
        let cursor = Some(Cursor::new(I::Item::default()));
        Self::read(ReadIterator { iter, cursor }, span, signals, type_)
    }

    /// Create a new [`ByteStream`] from an [`Iterator`] of [`Result`] bytes slices.
    ///
    /// The returned [`ByteStream`] will have a [`ByteStreamSource`] of `Read`.
    pub fn from_result_iter<I, T>(
        iter: I,
        span: Span,
        signals: Signals,
        type_: ByteStreamType,
    ) -> Self
    where
        I: IntoIterator<Item = Result<T, ShellError>>,
        I::IntoIter: Send + 'static,
        T: AsRef<[u8]> + Default + Send + 'static,
    {
        let iter = iter.into_iter();
        let cursor = Some(Cursor::new(T::default()));
        Self::read(ReadResultIterator { iter, cursor }, span, signals, type_)
    }

    /// Set the known size, in number of bytes, of the [`ByteStream`].
    pub fn with_known_size(mut self, size: Option<u64>) -> Self {
        self.known_size = size;
        self
    }

    /// Get a reference to the inner [`ByteStreamSource`] of the [`ByteStream`].
    pub fn source(&self) -> &ByteStreamSource {
        &self.stream
    }

    /// Get a mutable reference to the inner [`ByteStreamSource`] of the [`ByteStream`].
    pub fn source_mut(&mut self) -> &mut ByteStreamSource {
        &mut self.stream
    }

    /// Returns the [`Span`] associated with the [`ByteStream`].
    pub fn span(&self) -> Span {
        self.span
    }

    /// Changes the [`Span`] associated with the [`ByteStream`].
    pub fn with_span(mut self, span: Span) -> Self {
        self.span = span;
        self
    }

    /// Returns the [`ByteStreamType`] associated with the [`ByteStream`].
    /// Process interrupt signals associated with this stream.
    pub fn signals(&self) -> &Signals {
        &self.signals
    }

    pub fn type_(&self) -> ByteStreamType {
        self.type_
    }

    /// Returns the known size, in number of bytes, of the [`ByteStream`].
    pub fn known_size(&self) -> Option<u64> {
        self.known_size
    }

    /// Convert the [`ByteStream`] into its [`Reader`] which allows one to [`Read`] the raw bytes of the stream.
    ///
    /// [`Reader`] is buffered and also implements [`BufRead`].
    ///
    /// If the source of the [`ByteStream`] is [`ByteStreamSource::Child`] and the child has no stdout,
    /// then the stream is considered empty and `None` will be returned.
    pub fn reader(self) -> Option<Reader> {
        let reader = self.stream.reader()?;
        Some(Reader {
            reader: BufReader::new(reader),
            span: self.span,
            signals: self.signals,
        })
    }

    /// Convert the [`ByteStream`] into a [`Lines`] iterator where each element is a `Result<String, ShellError>`.
    ///
    /// There is no limit on how large each line will be. Ending new lines (`\n` or `\r\n`) are
    /// stripped from each line. A file read error ends iteration after yielding the error.
    /// In strict mode, a UTF-8 decoding error affects only the line that was read.
    ///
    /// If the source of the [`ByteStream`] is [`ByteStreamSource::Child`] and the child has no stdout,
    /// then the stream is considered empty and `None` will be returned.
    pub fn lines(self) -> Option<Lines> {
        Some(Lines::new(self.stream.reader()?, self.span, self.signals))
    }

    /// Like [`Self::lines`], but report a failed child process once stdout reaches EOF,
    /// even if it produced no output. Dropping the iterator early does not wait for the child.
    pub fn lines_with_exit_check(self) -> Lines {
        #[cfg(feature = "os")]
        let exit_status = match &self.stream {
            ByteStreamSource::Child(child) => Some(
                ExitStatusGuard::new(child.clone_exit_status_future(), child.clone_ignore_error())
                    .with_span(child.span()),
            ),
            _ => None,
        };
        let reader = self
            .stream
            .reader()
            .unwrap_or_else(|| SourceReader::Read(Box::new(io::empty())));
        Lines {
            #[cfg(feature = "os")]
            exit_status,
            ..Lines::new(reader, self.span, self.signals)
        }
    }

    /// Convert the [`ByteStream`] into a [`SplitRead`] iterator where each element is a `Result<String, ShellError>`.
    ///
    /// Each call to [`next`](Iterator::next) reads the currently available data from the byte
    /// stream source, until `delimiter` or the end of the stream is encountered.
    ///
    /// If the source of the [`ByteStream`] is [`ByteStreamSource::Child`] and the child has no stdout,
    /// then the stream is considered empty and `None` will be returned.
    pub fn split(self, delimiter: Vec<u8>) -> Option<SplitRead> {
        let reader = self.stream.reader()?;
        Some(SplitRead::new(reader, delimiter, self.span, self.signals))
    }

    /// Convert the [`ByteStream`] into a [`Chunks`] iterator where each element is a `Result<Value, ShellError>`.
    ///
    /// Each call to [`next`](Iterator::next) reads the currently available data from the byte stream source,
    /// up to a maximum size. The values are typed according to the [type](.type_()) of the
    /// stream, and if that type is [`Unknown`](ByteStreamType::Unknown), string values will be
    /// produced as long as the stream continues to parse as valid UTF-8, but binary values will
    /// be produced instead of the stream fails to parse as UTF-8 instead at any point.
    /// Any and all newlines are kept intact in each chunk.
    ///
    /// Where possible, prefer [`reader`](ByteStream::reader) or [`lines`](ByteStream::lines) over this method.
    /// Those methods are more likely to be used in a semantically correct way
    /// (and [`reader`](ByteStream::reader) is more efficient too).
    ///
    /// If the source of the [`ByteStream`] is [`ByteStreamSource::Child`] and the child has no stdout,
    /// then the stream is considered empty and `None` will be returned.
    pub fn chunks(self) -> Option<Chunks> {
        let reader = self.stream.reader()?;
        Some(Chunks::new(
            reader,
            self.span,
            self.signals,
            self.type_,
            self.preformatted,
        ))
    }

    /// Convert the [`ByteStream`] into its inner [`ByteStreamSource`].
    pub fn into_source(self) -> ByteStreamSource {
        self.stream
    }

    /// Attempt to convert the [`ByteStream`] into a [`Stdio`].
    ///
    /// This will succeed if the [`ByteStreamSource`] of the [`ByteStream`] is either:
    /// - [`File`](ByteStreamSource::File)
    /// - [`Child`](ByteStreamSource::Child) and the child has a stdout that is `Some(ChildPipe::Pipe(..))`,
    ///   and the shell isn't feeding its stdin, because nothing would be left to report if that fails.
    ///
    /// All other cases return an `Err` with the original [`ByteStream`] in it.
    pub fn into_stdio(mut self) -> Result<Stdio, Self> {
        match self.stream {
            ByteStreamSource::Read(..) => Err(self),
            ByteStreamSource::File(file) => Ok(file.into()),
            #[cfg(feature = "os")]
            ByteStreamSource::Child(child) => {
                if !child.is_stdin_fed()
                    && let ChildProcess {
                        stdout: Some(ChildPipe::Pipe(stdout)),
                        stderr,
                        ..
                    } = *child
                {
                    debug_assert!(stderr.is_none(), "stderr should not exist");
                    Ok(stdout.into())
                } else {
                    self.stream = ByteStreamSource::Child(child);
                    Err(self)
                }
            }
        }
    }

    /// Attempt to convert the [`ByteStream`] into a [`ChildProcess`].
    ///
    /// This will only succeed if the [`ByteStreamSource`] of the [`ByteStream`] is [`Child`](ByteStreamSource::Child).
    /// All other cases return an `Err` with the original [`ByteStream`] in it.
    #[cfg(feature = "os")]
    pub fn into_child(self) -> Result<ChildProcess, Self> {
        if let ByteStreamSource::Child(child) = self.stream {
            Ok(*child)
        } else {
            Err(self)
        }
    }

    /// Collect all the bytes of the [`ByteStream`] into a [`Vec<u8>`].
    ///
    /// Any trailing new lines are kept in the returned [`Vec`].
    pub fn into_bytes(self) -> Result<Vec<u8>, ShellError> {
        let span = self.span;
        let signals = self.signals;
        let from_io_error = IoError::factory(span, None);
        match self.stream {
            ByteStreamSource::Read(mut read) => {
                let mut buf = Vec::new();
                let mut chunk = [0; DEFAULT_BUF_SIZE];
                loop {
                    signals.check(&span)?;
                    match read.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(ShellErrorBridge::unpack(e, span)),
                    }
                }
                Ok(buf)
            }
            ByteStreamSource::File(mut file) => {
                let mut buf = Vec::new();
                let mut chunk = [0; DEFAULT_BUF_SIZE];
                loop {
                    signals.check(&span)?;
                    match file.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(ShellError::Io(from_io_error(e))),
                    }
                }
                Ok(buf)
            }
            #[cfg(feature = "os")]
            ByteStreamSource::Child(child) => child.into_bytes(),
        }
    }

    /// Collect the stream into a `String` in-memory. This can only succeed if the data contained is
    /// valid UTF-8.
    ///
    /// The trailing new line (`\n` or `\r\n`), if any, is removed from the [`String`] prior to
    /// being returned, if this is a stream coming from an external process or file.
    ///
    /// If the [type](.type_()) is specified as `Binary`, this operation always fails, even if the
    /// data would have been valid UTF-8.
    pub fn into_string(self) -> Result<String, ShellError> {
        let span = self.span;
        if self.type_.is_string_coercible() {
            let trim = self.stream.is_external();
            let bytes = self.into_bytes()?;
            let mut string = String::from_utf8(bytes).map_err(|err| ShellError::NonUtf8Custom {
                span,
                msg: err.to_string(),
            })?;
            if trim {
                trim_end_newline(&mut string);
            }
            Ok(string)
        } else {
            Err(ShellError::TypeMismatch {
                err_message: "expected string, but got binary".into(),
                span,
            })
        }
    }

    /// Collect all the bytes of the [`ByteStream`] into a [`Value`].
    ///
    /// If this is a `String` stream, invalid UTF-8 returns an error. For streams from an external
    /// process, the trailing newline (`\n` or `\r\n`), if any, is removed from the decoded string.
    ///
    /// If this is a `Binary` stream, a [`Value::Binary`] is returned with any trailing new lines
    /// preserved.
    ///
    /// If this is an `Unknown` stream, valid UTF-8 follows the `String` behavior. Otherwise, all
    /// bytes are preserved as a [`Value::Binary`].
    pub fn into_value(self) -> Result<Value, ShellError> {
        let span = self.span;
        let trim = self.stream.is_external();
        let preformatted = self.preformatted;
        let value = match self.type_ {
            // If the type is specified, then the stream should always become that type:
            ByteStreamType::Binary => Value::binary(self.into_bytes()?, span),
            // Fail on invalid UTF-8 rather than falling back to binary (unlike [`value_from_bytes`]).
            ByteStreamType::String => Value::string(self.into_string()?, span),
            // If the type is not specified, then it just depends on whether it parses or not:
            ByteStreamType::Unknown => {
                value_from_bytes(self.into_bytes()?, span, ByteStreamType::Unknown, trim)
            }
        };
        Ok(value.with_format_hint(preformatted))
    }

    /// Consume and drop all bytes of the [`ByteStream`].
    pub fn drain(self) -> Result<(), ShellError> {
        match self.stream {
            ByteStreamSource::Read(read) => {
                copy_with_signals(read, io::sink(), self.span, &self.signals)?;
                Ok(())
            }
            ByteStreamSource::File(_) => Ok(()),
            #[cfg(feature = "os")]
            ByteStreamSource::Child(child) => child.wait(),
        }
    }

    /// Print all bytes of the [`ByteStream`] to stdout or stderr.
    pub fn print(self, to_stderr: bool) -> Result<(), ShellError> {
        if to_stderr {
            self.write_to(&mut io::stderr())
        } else {
            self.write_to(&mut io::stdout())
        }
    }

    /// Write all bytes of the [`ByteStream`] to `dest`.
    pub fn write_to(self, dest: impl Write) -> Result<(), ShellError> {
        let span = self.span;
        let signals = &self.signals;
        match self.stream {
            ByteStreamSource::Read(read) => {
                copy_with_signals(read, dest, span, signals)?;
            }
            ByteStreamSource::File(file) => {
                copy_with_signals(file, dest, span, signals)?;
            }
            #[cfg(feature = "os")]
            ByteStreamSource::Child(mut child) => {
                // All `OutDest`s except `OutDest::PipeSeparate` will cause `stderr` to be `None`.
                // Only `save`, `tee`, and `complete` set the stderr `OutDest` to `OutDest::PipeSeparate`,
                // and those commands have proper simultaneous handling of stdout and stderr.
                debug_assert!(child.stderr.is_none(), "stderr should not exist");

                if let Some(stdout) = child.stdout.take() {
                    match stdout {
                        ChildPipe::Pipe(pipe) => {
                            copy_with_signals(pipe, dest, span, signals)?;
                        }
                        ChildPipe::Tee(tee) => {
                            copy_with_signals(tee, dest, span, signals)?;
                        }
                    }
                }
                child.wait()?;
            }
        }
        Ok(())
    }

    /// The process of an external whose stderr has its own pipe, which happens when the next
    /// command reads stdout and stderr apart (`complete`, `ignore`, `save`, `tee`).
    #[cfg(feature = "os")]
    pub fn child_with_separate_stderr(&mut self) -> Option<&mut ChildProcess> {
        match &mut self.stream {
            ByteStreamSource::Child(child) if child.stderr.is_some() => Some(child),
            _ => None,
        }
    }

    /// For an external whose stderr has its own pipe, a copy of the stream without the stderr,
    /// reading the same stdout from memory (see [`ChildProcess::copy_stdout`]). The stream itself
    /// still reads the same. `None` for any other stream.
    #[cfg(feature = "os")]
    pub fn copy_stdout(&mut self) -> Result<Option<Self>, ShellError> {
        let (span, signals, type_) = (self.span, self.signals.clone(), self.type_);
        let Some(child) = self.child_with_separate_stderr() else {
            return Ok(None);
        };
        let copy = ByteStreamSource::Child(Box::new(child.copy_stdout()?));
        Ok(Some(
            Self::new(copy, span, signals, type_).with_format_hint(self.preformatted),
        ))
    }

    /// Write the stream to `dest` like [`write_to`](Self::write_to), unless it's an external
    /// whose stderr has its own pipe, meaning the next command reads stdout and stderr apart.
    /// Then only stdout is written, and the stream comes back with the process and its stderr.
    #[cfg(feature = "os")]
    pub fn write_stdout_to(mut self, dest: impl Write) -> Result<Option<Self>, ShellError> {
        let ByteStreamSource::Child(child) = &mut self.stream else {
            return self.write_to(dest).map(|()| None);
        };
        if child.stderr.is_none() {
            return self.write_to(dest).map(|()| None);
        }
        if child.stdout.is_some() {
            // Read both pipes first, so the child can't block on stderr while stdout is written.
            child.buffer_pipes()?;
            if let Some(stdout) = child.stdout.take() {
                copy_with_signals(stdout, dest, self.span, &self.signals)?;
            }
        }
        Ok(Some(self))
    }
}

impl From<ByteStream> for PipelineData {
    fn from(stream: ByteStream) -> Self {
        Self::byte_stream(stream, None)
    }
}

struct ReadIterator<I>
where
    I: Iterator,
    I::Item: AsRef<[u8]>,
{
    iter: I,
    cursor: Option<Cursor<I::Item>>,
}

impl<I> Read for ReadIterator<I>
where
    I: Iterator,
    I::Item: AsRef<[u8]>,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(cursor) = self.cursor.as_mut() {
            let read = cursor.read(buf)?;
            if read == 0 {
                self.cursor = self.iter.next().map(Cursor::new);
            } else {
                return Ok(read);
            }
        }
        Ok(0)
    }
}

struct ReadResultIterator<I, T>
where
    I: Iterator<Item = Result<T, ShellError>>,
    T: AsRef<[u8]>,
{
    iter: I,
    cursor: Option<Cursor<T>>,
}

impl<I, T> Read for ReadResultIterator<I, T>
where
    I: Iterator<Item = Result<T, ShellError>>,
    T: AsRef<[u8]>,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(cursor) = self.cursor.as_mut() {
            let read = cursor.read(buf)?;
            if read == 0 {
                self.cursor = self
                    .iter
                    .next()
                    .transpose()
                    .map_err(ShellErrorBridge)?
                    .map(Cursor::new);
            } else {
                return Ok(read);
            }
        }
        Ok(0)
    }
}

/// See [`ByteStream::end_at_error`].
struct EndAtErrorReader {
    /// `None` once an error has ended the stream.
    reader: Option<Box<dyn Read + Send + 'static>>,
}

impl Read for EndAtErrorReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(reader) = &mut self.reader else {
            return Ok(0);
        };
        match reader.read(buf) {
            // Readers try again after this one.
            Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(err),
            Err(err) => match ShellErrorBridge::try_from(err) {
                Ok(ShellErrorBridge(err)) if !err.ends_try_stream() => {
                    Err(ShellErrorBridge(err).into())
                }
                _ => {
                    self.reader = None;
                    Ok(0)
                }
            },
            read => read,
        }
    }
}

pub struct Reader {
    reader: BufReader<SourceReader>,
    span: Span,
    signals: Signals,
}

impl Reader {
    pub fn span(&self) -> Span {
        self.span
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.signals.check(&self.span).map_err(ShellErrorBridge)?;
        self.reader.read(buf)
    }
}

impl BufRead for Reader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.signals.check(&self.span).map_err(ShellErrorBridge)?;
        self.reader.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.reader.consume(amt)
    }
}

pub struct Lines {
    reader: BufReader<SourceReader>,
    span: Span,
    signals: Signals,
    #[cfg(feature = "os")]
    exit_status: Option<ExitStatusGuard>,
    /// Controls UTF-8 decoding behavior for each line.
    ///
    /// When `false` (the default), invalid UTF-8 bytes are replaced with the Unicode
    /// replacement character (U+FFFD) using lossy conversion, so processing continues
    /// uninterrupted even if the input is not valid UTF-8.
    ///
    /// When `true`, any line containing invalid UTF-8 bytes will immediately produce
    /// a [`ShellError::NonUtf8`] error instead of a string value.
    strict: bool,
}

impl Lines {
    fn new(reader: SourceReader, span: Span, signals: Signals) -> Self {
        Self {
            reader: BufReader::new(reader),
            span,
            signals,
            #[cfg(feature = "os")]
            exit_status: None,
            strict: false,
        }
    }

    pub fn span(&self) -> Span {
        self.span
    }

    /// Sets the UTF-8 decoding mode for this iterator.
    ///
    /// When `strict` is `true`, any line that contains invalid UTF-8 bytes will yield
    /// a [`ShellError::NonUtf8`] error. When `false` (the default), invalid bytes are
    /// silently replaced with the Unicode replacement character (U+FFFD `\u{FFFD}`).
    pub fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }
}

impl Iterator for Lines {
    type Item = Result<String, ShellError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.signals.interrupted() {
            None
        } else {
            let mut buf = Vec::new();
            match self.reader.read_until(b'\n', &mut buf) {
                Ok(0) => {
                    #[cfg(feature = "os")]
                    if let Some(status) = self.exit_status.take()
                        && let Err(err) = check_exit_status_future_ok(status)
                    {
                        return Some(Err(err));
                    }
                    None
                }
                Ok(_) => {
                    let mut string = if self.strict {
                        match String::from_utf8(buf) {
                            Ok(s) => s,
                            Err(_) => return Some(Err(ShellError::NonUtf8 { span: self.span })),
                        }
                    } else {
                        String::from_utf8_lossy(&buf).into_owned()
                    };
                    trim_end_newline(&mut string);
                    Some(Ok(string))
                }
                Err(err) => {
                    // A file or pipe can return the same error forever. read_until already retries
                    // Interrupted. Other streams can still yield lines after an error.
                    let source = self.reader.get_mut();
                    if !matches!(source, SourceReader::Read(_)) {
                        *source = SourceReader::Read(Box::new(io::empty()));
                    }
                    // As in ChildProcess::check_exit, a failed stdin feed takes precedence
                    // over the exit status it may have caused.
                    #[cfg(feature = "os")]
                    {
                        self.exit_status = None;
                    }
                    Some(Err(ShellErrorBridge::unpack(err, self.span)))
                }
            }
        }
    }
}

pub struct SplitRead {
    internal: SplitReadInner<BufReader<SourceReader>>,
    span: Span,
    signals: Signals,
}

impl SplitRead {
    fn new(
        reader: SourceReader,
        delimiter: impl AsRef<[u8]>,
        span: Span,
        signals: Signals,
    ) -> Self {
        Self {
            internal: SplitReadInner::new(BufReader::new(reader), delimiter),
            span,
            signals,
        }
    }

    pub fn span(&self) -> Span {
        self.span
    }
}

impl Iterator for SplitRead {
    type Item = Result<Vec<u8>, ShellError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.signals.interrupted() {
            return None;
        }
        let span = self.span;
        self.internal
            .next()
            .map(|r| r.map_err(|err| ShellErrorBridge::unpack(err, span)))
    }
}

/// Turn a readable stream into [`Value`]s.
///
/// The `Value` type depends on the type of the stream ([`ByteStreamType`]). If `Unknown`, the
/// stream will return strings as long as UTF-8 parsing succeeds, but will start returning binary
/// if it fails.
pub struct Chunks {
    reader: BufReader<SourceReader>,
    pos: u64,
    error: bool,
    span: Span,
    signals: Signals,
    type_: ByteStreamType,
    preformatted: bool,
    /// Trailing incomplete UTF-8 bytes (at most 3) carried over from the previous chunk.
    pending: Vec<u8>,
}

impl Chunks {
    fn new(
        reader: SourceReader,
        span: Span,
        signals: Signals,
        type_: ByteStreamType,
        preformatted: bool,
    ) -> Self {
        Self {
            reader: BufReader::new(reader),
            pos: 0,
            error: false,
            span,
            signals,
            type_,
            preformatted,
            pending: Vec::new(),
        }
    }

    pub fn span(&self) -> Span {
        self.span
    }

    fn next_string(&mut self) -> Result<Option<String>, (Vec<u8>, ShellError)> {
        let span = self.span;
        let from_io_error = |err: std::io::Error| ShellErrorBridge::unpack(err, span);
        let non_utf8_error = |pos: u64| ShellError::NonUtf8Custom {
            msg: format!("invalid utf-8 sequence starting at index {pos}"),
            span,
        };

        let mut buf = std::mem::take(&mut self.pending);

        // If we have no carried-over bytes, pull an initial chunk from the reader.
        if buf.is_empty() {
            let bytes = self
                .reader
                .fill_buf()
                .map_err(from_io_error)
                .map_err(|err| (vec![], err))?;

            if bytes.is_empty() {
                return Ok(None);
            }

            let len = bytes.len();
            buf.extend_from_slice(bytes);
            self.reader.consume(len);
        }

        loop {
            match String::from_utf8(buf) {
                Ok(string) => {
                    self.pos += string.len() as u64;
                    return Ok(Some(string));
                }
                Err(err) if err.utf8_error().error_len().is_none() => {
                    let valid_up_to = err.utf8_error().valid_up_to();
                    let mut bytes = err.into_bytes();

                    if valid_up_to > 0 {
                        // Emit the valid UTF-8 prefix and carry over the trailing incomplete
                        // sequence (1..=3 bytes) for the next call.
                        self.pending = bytes.split_off(valid_up_to);
                        let string = String::from_utf8(bytes)
                            .expect("failed to parse utf-8 even after correcting error");
                        self.pos += string.len() as u64;
                        return Ok(Some(string));
                    }

                    // The buffer begins with an incomplete UTF-8 sequence (1..=3 bytes).
                    // Keep pulling bytes until it completes, becomes invalid, or hits EOF.
                    match self.reader.fill_buf() {
                        Ok([]) => {
                            let shell_error = non_utf8_error(self.pos);
                            self.pos += bytes.len() as u64;
                            return Err((bytes, shell_error));
                        }
                        Ok(more_bytes) => {
                            let len = more_bytes.len();
                            bytes.extend_from_slice(more_bytes);
                            self.reader.consume(len);
                            buf = bytes;
                        }
                        Err(err) => return Err((bytes, from_io_error(err))),
                    }
                }
                Err(err) => {
                    // There is an invalid UTF-8 sequence we cannot recover from.
                    let shell_error = non_utf8_error(self.pos);
                    let bytes = err.into_bytes();
                    self.pos += bytes.len() as u64;
                    return Err((bytes, shell_error));
                }
            }
        }
    }
}

impl Iterator for Chunks {
    type Item = Result<Value, ShellError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.error || self.signals.interrupted() {
            None
        } else {
            match self.type_ {
                // Binary should always be binary
                ByteStreamType::Binary => {
                    let buf = match self.reader.fill_buf() {
                        Ok(buf) => buf,
                        Err(err) => {
                            self.error = true;
                            return Some(Err(ShellErrorBridge::unpack(err, self.span)));
                        }
                    };
                    if !buf.is_empty() {
                        let len = buf.len();
                        let value = Value::binary(buf, self.span);
                        self.reader.consume(len);
                        self.pos += len as u64;
                        Some(Ok(value))
                    } else {
                        None
                    }
                }
                // String produces an error if UTF-8 can't be parsed
                ByteStreamType::String => match self.next_string().transpose()? {
                    Ok(string) => Some(Ok(
                        Value::string(string, self.span).with_format_hint(self.preformatted)
                    )),
                    Err((_, err)) => {
                        self.error = true;
                        Some(Err(err))
                    }
                },
                // For Unknown, we try to create strings, but we switch to binary mode if we
                // fail
                ByteStreamType::Unknown => {
                    match self.next_string().transpose()? {
                        Ok(string) => {
                            Some(Ok(Value::string(string, self.span)
                                .with_format_hint(self.preformatted)))
                        }
                        Err((buf, _)) if !buf.is_empty() => {
                            // Switch to binary mode
                            self.type_ = ByteStreamType::Binary;
                            Some(Ok(Value::binary(buf, self.span)))
                        }
                        Err((_, err)) => {
                            self.error = true;
                            Some(Err(err))
                        }
                    }
                }
            }
        }
    }
}

fn trim_end_newline(string: &mut String) {
    if string.ends_with('\n') {
        string.pop();
        if string.ends_with('\r') {
            string.pop();
        }
    }
}

/// Convert all bytes of a collected stream into a [`Value`].
///
/// - [`ByteStreamType::Binary`] → binary (no decode)
/// - [`ByteStreamType::String`] / [`ByteStreamType::Unknown`] → UTF-8 string when valid, else binary
///
/// Invalid UTF-8, including an incomplete code point at EOF, is preserved as binary.
/// Set `trim_trailing_newline` to remove one trailing `\n` or `\r\n` from a decoded string.
pub fn value_from_bytes(
    bytes: Vec<u8>,
    span: Span,
    type_: ByteStreamType,
    trim_trailing_newline: bool,
) -> Value {
    if matches!(type_, ByteStreamType::Binary) {
        return Value::binary(bytes, span);
    }

    match String::from_utf8(bytes) {
        Ok(mut s) => {
            if trim_trailing_newline {
                trim_end_newline(&mut s);
            }
            Value::string(s, span)
        }
        Err(err) => Value::binary(err.into_bytes(), span),
    }
}

#[cfg(unix)]
pub(crate) fn convert_file<T: From<OwnedFd>>(file: impl Into<OwnedFd>) -> T {
    file.into().into()
}

#[cfg(windows)]
pub(crate) fn convert_file<T: From<OwnedHandle>>(file: impl Into<OwnedHandle>) -> T {
    file.into().into()
}

const DEFAULT_BUF_SIZE: usize = 8192;

pub fn copy_with_signals(
    mut reader: impl Read,
    mut writer: impl Write,
    span: Span,
    signals: &Signals,
) -> Result<u64, ShellError> {
    let from_io_error = IoError::factory(span, None);
    if signals.is_empty() {
        match io::copy(&mut reader, &mut writer) {
            Ok(n) => {
                writer.flush().map_err(&from_io_error)?;
                Ok(n)
            }
            Err(err) => {
                let _ = writer.flush();
                Err(ShellErrorBridge::unpack(err, span))
            }
        }
    } else {
        // #[cfg(any(target_os = "linux", target_os = "android"))]
        // {
        //     return crate::sys::kernel_copy::copy_spec(reader, writer);
        // }
        match generic_copy(&mut reader, &mut writer, span, signals) {
            Ok(len) => {
                writer.flush().map_err(&from_io_error)?;
                Ok(len)
            }
            Err(err) => {
                let _ = writer.flush();
                Err(err)
            }
        }
    }
}

// Copied from [`std::io::copy`]
fn generic_copy(
    mut reader: impl Read,
    mut writer: impl Write,
    span: Span,
    signals: &Signals,
) -> Result<u64, ShellError> {
    let from_io_error = IoError::factory(span, None);
    let buf = &mut [0; DEFAULT_BUF_SIZE];
    let mut len = 0;
    loop {
        signals.check(&span)?;
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(ShellErrorBridge::unpack(e, span)),
        };
        len += n;
        writer.write_all(&buf[..n]).map_err(&from_io_error)?;
    }
    Ok(len as u64)
}

struct ReadGenerator<F>
where
    F: FnMut(&mut Vec<u8>) -> Result<bool, ShellError> + Send + 'static,
{
    buffer: Cursor<Vec<u8>>,
    generator: F,
}

impl<F> BufRead for ReadGenerator<F>
where
    F: FnMut(&mut Vec<u8>) -> Result<bool, ShellError> + Send + 'static,
{
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        // We have to loop, because it's important that we don't leave the buffer empty unless we're
        // truly at the end of the stream.
        while self.buffer.fill_buf()?.is_empty() {
            // Reset the cursor to the beginning and truncate
            self.buffer.set_position(0);
            self.buffer.get_mut().clear();
            // Ask the generator to generate data
            if !(self.generator)(self.buffer.get_mut()).map_err(ShellErrorBridge)? {
                // End of stream
                break;
            }
        }
        self.buffer.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.buffer.consume(amt);
    }
}

impl<F> Read for ReadGenerator<F>
where
    F: FnMut(&mut Vec<u8>) -> Result<bool, ShellError> + Send + 'static,
{
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Straightforward implementation on top of BufRead
        let slice = self.fill_buf()?;
        let len = buf.len().min(slice.len());
        buf[..len].copy_from_slice(&slice[..len]);
        self.consume(len);
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_utils::SharedCow;

    #[cfg(unix)]
    #[test]
    fn lines_end_after_a_file_fails_to_read() {
        let dir = File::open(".").expect("open directory");
        let mut lines = ByteStream::file(dir, Span::test_data(), Signals::empty())
            .lines()
            .expect("lines");
        assert!(matches!(lines.next(), Some(Err(_))));
        assert!(lines.next().is_none());
    }

    #[cfg(feature = "os")]
    #[test]
    fn checked_lines_report_failure_once_even_without_a_stdout_pipe() {
        let span = Span::test_data();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(nu_system::ExitStatus::Exited(42)))
            .expect("send exit status");
        let child = ChildProcess::from_raw(None, None, Some(rx), span);
        let mut lines = ByteStream::child(child, span).lines_with_exit_check();
        assert!(matches!(
            lines.next(),
            Some(Err(ShellError::NonZeroExitCode { exit_code, .. })) if exit_code.get() == 42
        ));
        assert!(lines.next().is_none());
    }

    fn test_chunks<T>(data: Vec<T>, type_: ByteStreamType) -> Chunks
    where
        T: AsRef<[u8]> + Default + Send + 'static,
    {
        let reader = ReadIterator {
            iter: data.into_iter(),
            cursor: Some(Cursor::new(T::default())),
        };
        Chunks::new(
            SourceReader::Read(Box::new(reader)),
            Span::test_data(),
            Signals::empty(),
            type_,
            false,
        )
    }

    #[test]
    fn chunks_read_binary_passthrough() {
        let bins = vec![&[0, 1][..], &[2, 3][..]];
        let iter = test_chunks(bins.clone(), ByteStreamType::Binary);

        let bins_values: Vec<Value> = bins
            .into_iter()
            .map(|bin| Value::binary(bin, Span::test_data()))
            .collect();
        assert_eq!(
            bins_values,
            iter.collect::<Result<Vec<Value>, _>>().expect("error")
        );
    }

    #[test]
    fn read_binary_shares_data() {
        let data = SharedCow::new(vec![0, 1, 2, 3]);
        let stream = ByteStream::read_binary(data.clone(), Span::test_data(), Signals::empty());

        assert_eq!(SharedCow::ref_count(&data), 2);
        assert_eq!(stream.into_bytes().expect("error"), data.as_slice());
    }

    #[test]
    fn into_value_unknown_from_reader() {
        let cases: &[(&[u8], Value)] = &[
            (b"", Value::test_string("")),
            (b"\xe6", Value::test_binary(b"\xe6")),
            (b"Nushell\xe6", Value::test_binary(b"Nushell\xe6")),
            (b"hello\xe2\x82", Value::test_binary(b"hello\xe2\x82")),
            (b"hello\n\xe2\x82", Value::test_binary(b"hello\n\xe2\x82")),
            (b"hello\n", Value::test_string("hello\n")),
            (b"hello\r\n", Value::test_string("hello\r\n")),
        ];

        for (bytes, expected) in cases {
            let stream = ByteStream::read(
                *bytes,
                Span::test_data(),
                Signals::empty(),
                ByteStreamType::Unknown,
            );
            assert_eq!(
                &stream.into_value().expect("collect stream"),
                expected,
                "input: {bytes:?}",
            );
        }
    }

    #[cfg(feature = "os")]
    #[test]
    fn into_value_unknown_from_child() {
        let cases: &[(&[u8], Value)] = &[
            (b"", Value::test_string("")),
            (b"\xe6", Value::test_binary(b"\xe6")),
            (b"Nushell\xe6", Value::test_binary(b"Nushell\xe6")),
            (b"hello\n\xe2\x82", Value::test_binary(b"hello\n\xe2\x82")),
            (b"hello\n", Value::test_string("hello")),
            (b"hello\r\n", Value::test_string("hello")),
        ];

        for (bytes, expected) in cases {
            let span = Span::test_data();
            let (reader, mut writer) = os_pipe::pipe().expect("create pipe");
            writer.write_all(bytes).expect("write stdout");
            drop(writer);
            let child = ChildProcess::from_raw(Some(reader), None, None, span);
            let stream = ByteStream::child(child, span);
            assert_eq!(
                &stream.into_value().expect("collect stdout"),
                expected,
                "input: {bytes:?}",
            );
        }
    }

    #[test]
    fn chunks_read_string_clean() {
        let strs = vec!["Nushell", "が好きです"];
        let iter = test_chunks(strs.clone(), ByteStreamType::String);

        let strs_values: Vec<Value> = strs
            .into_iter()
            .map(|string| Value::string(string, Span::test_data()))
            .collect();
        assert_eq!(
            strs_values,
            iter.collect::<Result<Vec<Value>, _>>().expect("error")
        );
    }

    #[test]
    fn chunks_read_string_split_boundary() {
        let real = "Nushell最高!";
        let chunks = vec![&b"Nushell\xe6"[..], &b"\x9c\x80\xe9"[..], &b"\xab\x98!"[..]];
        let iter = test_chunks(chunks.clone(), ByteStreamType::String);

        let mut string = String::new();
        for value in iter {
            let chunk_string = value.expect("error").into_string().expect("not a string");
            string.push_str(&chunk_string);
        }
        assert_eq!(real, string);
    }

    #[test]
    fn chunks_read_string_utf8_error() {
        let chunks = vec![&b"Nushell\xe6"[..], &b"\x9c\x80\xe9"[..], &b"\xab"[..]];
        let iter = test_chunks(chunks, ByteStreamType::String);

        let mut string = String::new();
        for value in iter {
            match value {
                Ok(value) => string.push_str(&value.into_string().expect("not a string")),
                Err(err) => {
                    println!("string so far: {string:?}");
                    println!("got error: {err:?}");
                    assert!(!string.is_empty());
                    assert!(matches!(err, ShellError::NonUtf8Custom { .. }));
                    return;
                }
            }
        }
        panic!("no error");
    }

    #[test]
    fn chunks_read_unknown_fallback() {
        let chunks = vec![&b"Nushell"[..], &b"\x9c\x80\xe9abcd"[..], &b"efgh"[..]];
        let mut iter = test_chunks(chunks, ByteStreamType::Unknown);

        let mut get = || iter.next().expect("end of iter").expect("error");

        assert_eq!(Value::test_string("Nushell"), get());
        assert_eq!(Value::test_binary(b"\x9c\x80\xe9abcd"), get());
        // Once it's in binary mode it won't go back
        assert_eq!(Value::test_binary(b"efgh"), get());
    }

    #[test]
    fn chunks_read_string_split_single_byte_chunks() {
        let real = "😀最高!";
        let chunks: Vec<&[u8]> = real.as_bytes().chunks(1).collect();
        let iter = test_chunks(chunks, ByteStreamType::String);

        let mut string = String::new();
        for value in iter {
            let chunk_string = value.expect("error").into_string().expect("not a string");
            assert!(!chunk_string.is_empty(), "unexpected empty string chunk");
            string.push_str(&chunk_string);
        }
        assert_eq!(real, string);
    }

    #[test]
    fn chunks_read_string_split_small_mixed_chunks() {
        let cases: &[(&str, Vec<&[u8]>)] = &[
            ("a中", vec![b"a\xe4", b"\xb8", b"\xad"]),
            ("😀", vec![b"\xf0\x9f", b"\x98", b"\x80"]),
        ];

        for (expected, chunks) in cases {
            let iter = test_chunks(chunks.clone(), ByteStreamType::String);
            let mut string = String::new();
            for value in iter {
                let chunk_string = value.expect("error").into_string().expect("not a string");
                assert!(!chunk_string.is_empty(), "unexpected empty string chunk");
                string.push_str(&chunk_string);
            }
            assert_eq!(*expected, string);
        }
    }

    #[test]
    fn chunks_read_string_truncated_utf8_at_eof() {
        let chunks = vec![&b"Nushell\xe6"[..]];
        let iter = test_chunks(chunks, ByteStreamType::String);

        let mut string = String::new();
        let mut saw_error = false;
        for value in iter {
            match value {
                Ok(value) => string.push_str(&value.into_string().expect("not a string")),
                Err(err) => {
                    assert!(matches!(err, ShellError::NonUtf8Custom { .. }));
                    saw_error = true;
                    break;
                }
            }
        }
        assert_eq!("Nushell", string);
        assert!(
            saw_error,
            "expected NonUtf8Custom error for truncated UTF-8 at EOF"
        );
    }

    #[test]
    fn chunks_read_unknown_truncated_utf8_at_eof() {
        let chunks = vec![&b"Nushell\xe6"[..]];
        let values: Vec<Value> = test_chunks(chunks, ByteStreamType::Unknown)
            .collect::<Result<Vec<_>, _>>()
            .expect("error");

        assert_eq!(
            values,
            vec![Value::test_string("Nushell"), Value::test_binary(b"\xe6")]
        );
    }

    #[test]
    fn chunks_read_unknown_split_single_byte_chunks() {
        let chunks: Vec<&[u8]> = "😀ok".as_bytes().chunks(1).collect();
        let values: Vec<Value> = test_chunks(chunks, ByteStreamType::Unknown)
            .collect::<Result<Vec<_>, _>>()
            .expect("error");

        assert_eq!(
            values,
            vec![
                Value::test_string("😀"),
                Value::test_string("o"),
                Value::test_string("k"),
            ]
        );
    }
}
