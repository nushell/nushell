// Credit to https://github.com/hulthe/nu_plugin_msgpack for the original idea, though the
// implementation here is unique.

use std::{
    error::Error,
    io::{self, Cursor, ErrorKind, Read},
    string::FromUtf8Error,
};

use byteorder::{BigEndian, ReadBytesExt};
use nu_engine::command_prelude::*;
use nu_protocol::DateTime;
use nu_protocol::{
    Signals,
    shell_error::{bridge::ShellErrorBridge, generic::GenericError},
};
use rmp::decode::{self as mp, ValueReadError};

/// Max recursion depth
const MAX_DEPTH: usize = 50;

/// Maximum upfront buffer capacity for `str`/`bin` payloads; larger valid payloads
/// grow the buffer incrementally as bytes are read from the stream.
const MAX_PREALLOC_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct FromMsgpack;

impl Command for FromMsgpack {
    fn name(&self) -> &str {
        "from msgpack"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_type(Type::Binary, Type::Any)
            .switch("objects", "Read multiple objects from input.", None)
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Convert MessagePack data into Nu values."
    }

    fn extra_description(&self) -> &str {
        "
Not all values are representable as MessagePack.

The datetime extension type is read as dates. MessagePack binary values are
read to their Nu equivalent. Most other types are read in an analogous way to
`from json`, and may not convert to the exact same type if `to msgpack` was
used originally to create the data.

MessagePack: https://msgpack.org/
"
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Read a list of values from MessagePack.",
                example: "0x[93A3666F6F2AC2] | from msgpack",
                result: Some(Value::test_list(vec![
                    Value::test_string("foo"),
                    Value::test_int(42),
                    Value::test_bool(false),
                ])),
            },
            Example {
                description: "Read a stream of multiple values from MessagePack.",
                example: "0x[81A76E757368656C6CA5726F636B73A9736572696F75736C79] | from msgpack --objects",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "nushell" => Value::test_string("rocks"),
                    }),
                    Value::test_string("seriously"),
                ])),
            },
            Example {
                description: "Read a table from MessagePack.",
                example: "0x[9282AA6576656E745F6E616D65B141706F6C6C6F203131204C616E64696E67A474696D65C70CFF00000000FFFFFFFFFF2CAB5B82AA6576656E745F6E616D65B44E757368656C6C20666972737420636F6D6D6974A474696D65D6FF5CD5ADE0] | from msgpack",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "event_name" => Value::test_string("Apollo 11 Landing"),
                        "time" => Value::test_date(
                            DateTime::parse_rfc3339("1969-07-24T16:50:35Z")
                                .expect("example date is valid")
                        )
                    }),
                    Value::test_record(record! {
                        "event_name" => Value::test_string("Nushell first commit"),
                        "time" => Value::test_date(
                            DateTime::parse_rfc3339("2019-05-10T16:59:12Z")
                                .expect("example date is valid")
                        )
                    }),
                ])),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let objects = call.has_flag(engine_state, stack, "objects")?;
        let opts = Opts {
            span: call.head,
            objects,
            signals: engine_state.signals().clone(),
        };
        let metadata = input.take_metadata().map(|md| md.with_content_type(None));
        let out = match input {
            // Deserialize from a byte buffer
            PipelineData::Value(Value::Binary { val: bytes, .. }, _) => {
                read_msgpack(Cursor::new(bytes), opts)
            }
            // Deserialize from a raw stream directly without having to collect it
            PipelineData::ByteStream(stream, ..) => {
                let span = stream.span();
                if let Some(reader) = stream.reader() {
                    read_msgpack(reader, opts)
                } else {
                    Err(ShellError::PipelineMismatch {
                        exp_input_type: "binary or byte stream".into(),
                        dst_span: call.head,
                        src_span: span,
                    })
                }
            }
            input => Err(ShellError::PipelineMismatch {
                exp_input_type: "binary or byte stream".into(),
                dst_span: call.head,
                src_span: input.span().unwrap_or(call.head),
            }),
        };
        out.map(|pd| pd.set_metadata(metadata))
    }
}

#[derive(Debug)]
pub(crate) enum ReadError {
    MaxDepth(Span),
    /// Clean end of the stream at an object boundary.
    Eof(io::Error, Span),
    Io(io::Error, Span),
    TypeMismatch(rmp::Marker, Span),
    Utf8(FromUtf8Error, Span),
    Shell(Box<ShellError>),
}

impl From<Box<ShellError>> for ReadError {
    fn from(v: Box<ShellError>) -> Self {
        Self::Shell(v)
    }
}

impl From<ShellError> for ReadError {
    fn from(value: ShellError) -> Self {
        Box::new(value).into()
    }
}

impl From<Spanned<ValueReadError>> for ReadError {
    fn from(value: Spanned<ValueReadError>) -> Self {
        match value.item {
            // All I/O errors:
            ValueReadError::InvalidMarkerRead(err) | ValueReadError::InvalidDataRead(err) => {
                ReadError::Io(err, value.span)
            }
            ValueReadError::TypeMismatch(marker) => ReadError::TypeMismatch(marker, value.span),
        }
    }
}

impl From<Spanned<io::Error>> for ReadError {
    fn from(value: Spanned<io::Error>) -> Self {
        ReadError::Io(value.item, value.span)
    }
}

impl From<Spanned<FromUtf8Error>> for ReadError {
    fn from(value: Spanned<FromUtf8Error>) -> Self {
        ReadError::Utf8(value.item, value.span)
    }
}

impl From<ReadError> for ShellError {
    fn from(value: ReadError) -> Self {
        match value {
            ReadError::MaxDepth(span) => ShellError::Generic(GenericError::new(
                "MessagePack data is nested too deeply",
                format!("exceeded depth limit ({MAX_DEPTH})"),
                span,
            )),
            ReadError::Eof(err, span) | ReadError::Io(err, span) => {
                match ShellErrorBridge::try_from(err) {
                    Ok(ShellErrorBridge(err)) => err,
                    Err(err) => ShellError::Generic(
                        GenericError::new(
                            "Error while reading MessagePack data",
                            err.to_string(),
                            span,
                        )
                        .with_inner(
                            err.source()
                                .and_then(|s| s.downcast_ref::<ShellError>())
                                .cloned()
                                .into_iter()
                                .collect::<Vec<_>>(),
                        ),
                    ),
                }
            }
            ReadError::TypeMismatch(marker, span) => ShellError::Generic(GenericError::new(
                "Invalid marker while reading MessagePack data",
                format!("unexpected {marker:?} in data"),
                span,
            )),
            ReadError::Utf8(err, span) => ShellError::NonUtf8Custom {
                msg: format!("in MessagePack data: {err}"),
                span,
            },
            ReadError::Shell(err) => *err,
        }
    }
}

pub(crate) struct Opts {
    pub span: Span,
    pub objects: bool,
    pub signals: Signals,
}

/// Read single or multiple values into PipelineData
pub(crate) fn read_msgpack(
    mut input: impl io::Read + Send + 'static,
    opts: Opts,
) -> Result<PipelineData, ShellError> {
    let Opts {
        span,
        objects,
        signals,
    } = opts;
    if objects {
        // Make an iterator that reads multiple values from the reader
        let mut done = false;
        Ok(std::iter::from_fn(move || {
            if !done {
                let result = read_value(&mut input, span, 0);
                match result {
                    Ok(value) => Some(value),
                    // A clean EOF between objects ends the stream; an EOF
                    // inside an object's payload is an error.
                    Err(ReadError::Eof(_, _)) => {
                        done = true;
                        None
                    }
                    Err(other_err) => {
                        done = true;
                        Some(Value::error(other_err.into(), span))
                    }
                }
            } else {
                None
            }
        })
        .into_pipeline_data(span, signals))
    } else {
        // Read a single value and then make sure it's EOF
        let result = read_value(&mut input, span, 0)?;
        assert_eof(&mut input, span)?;
        Ok(result.into_pipeline_data())
    }
}

fn read_value(input: &mut impl io::Read, span: Span, depth: usize) -> Result<Value, ReadError> {
    // Prevent stack overflow
    if depth >= MAX_DEPTH {
        return Err(ReadError::MaxDepth(span));
    }

    // Only an EOF before a top-level marker is a clean end of the stream;
    // anywhere else, including inside a container, it is an error.
    let marker = mp::read_marker(input).map_err(|mp::MarkerReadError(err)| {
        if depth == 0 && err.kind() == ErrorKind::UnexpectedEof {
            ReadError::Eof(err, span)
        } else {
            ReadError::Io(err, span)
        }
    })?;

    // We decide what kind of value to make depending on the marker. rmp doesn't really provide us
    // a lot of utilities for reading the data after the marker, I think they assume you want to
    // use rmp-serde or rmpv, but we don't have that kind of serde implementation for Value and so
    // hand-written deserialization is going to be the fastest
    match marker {
        rmp::Marker::FixPos(num) => Ok(Value::int(num as i64, span)),
        rmp::Marker::FixNeg(num) => Ok(Value::int(num as i64, span)),
        rmp::Marker::Null => Ok(Value::nothing(span)),
        rmp::Marker::True => Ok(Value::bool(true, span)),
        rmp::Marker::False => Ok(Value::bool(false, span)),
        rmp::Marker::U8 => from_int(input.read_u8(), span),
        rmp::Marker::U16 => from_int(input.read_u16::<BigEndian>(), span),
        rmp::Marker::U32 => from_int(input.read_u32::<BigEndian>(), span),
        rmp::Marker::U64 => {
            // u64 can be too big
            let val_u64 = input.read_u64::<BigEndian>().err_span(span)?;
            val_u64
                .try_into()
                .map(|val| Value::int(val, span))
                .map_err(|err| {
                    ShellError::Generic(GenericError::new(
                        "MessagePack integer too big for Nushell",
                        err.to_string(),
                        span,
                    ))
                    .into()
                })
        }
        rmp::Marker::I8 => from_int(input.read_i8(), span),
        rmp::Marker::I16 => from_int(input.read_i16::<BigEndian>(), span),
        rmp::Marker::I32 => from_int(input.read_i32::<BigEndian>(), span),
        rmp::Marker::I64 => from_int(input.read_i64::<BigEndian>(), span),
        rmp::Marker::F32 => Ok(Value::float(
            input.read_f32::<BigEndian>().err_span(span)? as f64,
            span,
        )),
        rmp::Marker::F64 => Ok(Value::float(
            input.read_f64::<BigEndian>().err_span(span)?,
            span,
        )),
        rmp::Marker::FixStr(len) => read_str(input, len as usize, span),
        rmp::Marker::Str8 => {
            let len = input.read_u8().err_span(span)?;
            read_str(input, len as usize, span)
        }
        rmp::Marker::Str16 => {
            let len = input.read_u16::<BigEndian>().err_span(span)?;
            read_str(input, len as usize, span)
        }
        rmp::Marker::Str32 => {
            let len = input.read_u32::<BigEndian>().err_span(span)?;
            read_str(input, len as usize, span)
        }
        rmp::Marker::Bin8 => {
            let len = input.read_u8().err_span(span)?;
            read_bin(input, len as usize, span)
        }
        rmp::Marker::Bin16 => {
            let len = input.read_u16::<BigEndian>().err_span(span)?;
            read_bin(input, len as usize, span)
        }
        rmp::Marker::Bin32 => {
            let len = input.read_u32::<BigEndian>().err_span(span)?;
            read_bin(input, len as usize, span)
        }
        rmp::Marker::FixArray(len) => read_array(input, len as usize, span, depth),
        rmp::Marker::Array16 => {
            let len = input.read_u16::<BigEndian>().err_span(span)?;
            read_array(input, len as usize, span, depth)
        }
        rmp::Marker::Array32 => {
            let len = input.read_u32::<BigEndian>().err_span(span)?;
            read_array(input, len as usize, span, depth)
        }
        rmp::Marker::FixMap(len) => read_map(input, len as usize, span, depth),
        rmp::Marker::Map16 => {
            let len = input.read_u16::<BigEndian>().err_span(span)?;
            read_map(input, len as usize, span, depth)
        }
        rmp::Marker::Map32 => {
            let len = input.read_u32::<BigEndian>().err_span(span)?;
            read_map(input, len as usize, span, depth)
        }
        rmp::Marker::FixExt1 => read_ext(input, 1, span),
        rmp::Marker::FixExt2 => read_ext(input, 2, span),
        rmp::Marker::FixExt4 => read_ext(input, 4, span),
        rmp::Marker::FixExt8 => read_ext(input, 8, span),
        rmp::Marker::FixExt16 => read_ext(input, 16, span),
        rmp::Marker::Ext8 => {
            let len = input.read_u8().err_span(span)?;
            read_ext(input, len as usize, span)
        }
        rmp::Marker::Ext16 => {
            let len = input.read_u16::<BigEndian>().err_span(span)?;
            read_ext(input, len as usize, span)
        }
        rmp::Marker::Ext32 => {
            let len = input.read_u32::<BigEndian>().err_span(span)?;
            read_ext(input, len as usize, span)
        }
        mk @ rmp::Marker::Reserved => Err(ReadError::TypeMismatch(mk, span)),
    }
}

/// Read exactly `len` bytes without upfront-allocating more than `MAX_PREALLOC_BYTES`.
/// Returns `ReadError::Io(ErrorKind::UnexpectedEof)` if fewer than `len` bytes are available.
fn read_exact_bounded(
    input: &mut impl io::Read,
    len: usize,
    span: Span,
) -> Result<Vec<u8>, ReadError> {
    let mut buf = Vec::with_capacity(len.min(MAX_PREALLOC_BYTES));
    input
        .by_ref()
        .take(len as u64)
        .read_to_end(&mut buf)
        .err_span(span)?;
    if buf.len() != len {
        return Err(ReadError::Io(
            io::Error::from(ErrorKind::UnexpectedEof),
            span,
        ));
    }
    Ok(buf)
}

fn read_str(input: &mut impl io::Read, len: usize, span: Span) -> Result<Value, ReadError> {
    let buf = read_exact_bounded(input, len, span)?;
    Ok(Value::string(String::from_utf8(buf).err_span(span)?, span))
}

fn read_bin(input: &mut impl io::Read, len: usize, span: Span) -> Result<Value, ReadError> {
    let buf = read_exact_bounded(input, len, span)?;
    Ok(Value::binary(buf, span))
}

fn read_array(
    input: &mut impl io::Read,
    len: usize,
    span: Span,
    depth: usize,
) -> Result<Value, ReadError> {
    let vec = (0..len)
        .map(|_| read_value(input, span, depth + 1))
        .collect::<Result<Vec<Value>, ReadError>>()?;
    Ok(Value::list(vec, span))
}

fn read_map(
    input: &mut impl io::Read,
    len: usize,
    span: Span,
    depth: usize,
) -> Result<Value, ReadError> {
    let rec = (0..len)
        .map(|_| {
            let key = read_value(input, span, depth + 1)?
                .into_string()
                .map_err(|_| {
                    ShellError::Generic(GenericError::new(
                        "Invalid non-string value in MessagePack map",
                        "only maps with string keys are supported",
                        span,
                    ))
                })?;
            let val = read_value(input, span, depth + 1)?;
            Ok((key, val))
        })
        .collect::<Result<Record, ReadError>>()?;
    Ok(Value::record(rec, span))
}

fn read_ext(input: &mut impl io::Read, len: usize, span: Span) -> Result<Value, ReadError> {
    let ty = input.read_i8().err_span(span)?;
    match (ty, len) {
        // "timestamp 32" - u32 seconds only
        (-1, 4) => {
            let seconds = input.read_u32::<BigEndian>().err_span(span)?;
            make_date(seconds as i64, 0, span)
        }
        // "timestamp 64" - nanoseconds + seconds packed into u64
        (-1, 8) => {
            let packed = input.read_u64::<BigEndian>().err_span(span)?;
            let nanos = packed >> 34;
            let secs = packed & ((1 << 34) - 1);
            make_date(secs as i64, nanos as u32, span)
        }
        // "timestamp 96" - nanoseconds + seconds
        (-1, 12) => {
            let nanos = input.read_u32::<BigEndian>().err_span(span)?;
            let secs = input.read_i64::<BigEndian>().err_span(span)?;
            make_date(secs, nanos, span)
        }
        _ => Err(ShellError::Generic(
            GenericError::new(
                "Unknown MessagePack extension",
                format!("encountered extension type {ty}, length {len}"),
                span,
            )
            .with_help("only the timestamp extension (-1) is supported"),
        )
        .into()),
    }
}

fn make_date(secs: i64, nanos: u32, span: Span) -> Result<Value, ReadError> {
    match DateTime::from_unix_timestamp(secs, nanos, jiff::tz::Offset::UTC) {
        Some(dt) => Ok(Value::date(dt, span)),
        None => Err(ShellError::Generic(
            GenericError::new(
                "Invalid MessagePack timestamp",
                "datetime is out of supported range",
                span,
            )
            .with_help("nanoseconds must be less than 1 billion"),
        )
        .into()),
    }
}

fn from_int<T>(num: Result<T, std::io::Error>, span: Span) -> Result<Value, ReadError>
where
    T: Into<i64>,
{
    num.map(|num| Value::int(num.into(), span))
        .map_err(|err| ReadError::Io(err, span))
}

/// Return an error if this is not the end of file.
///
/// This can help detect if parsing succeeded incorrectly, perhaps due to corruption.
fn assert_eof(input: &mut impl io::Read, span: Span) -> Result<(), ShellError> {
    let mut buf = [0u8];
    match input.read_exact(&mut buf) {
        // End of file
        Err(_) => Ok(()),
        // More bytes
        Ok(()) => Err(ShellError::Generic(
            GenericError::new(
                "Additional data after end of MessagePack object",
                "there was more data available after parsing",
                span,
            )
            .with_help(
                "this might be invalid data, but you can use `from msgpack --objects` to read multiple objects",
            ),
        )),
    }
}

#[cfg(test)]
mod test {
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;

    use crate::Reject;
    use crate::{Metadata, MetadataSet, ToMsgpack};

    use super::*;

    #[test]
    fn objects_error_on_truncated_object() {
        let opts = Opts {
            span: Span::test_data(),
            objects: true,
            signals: Signals::empty(),
        };
        let values: Vec<Value> = read_msgpack(Cursor::new(vec![0x01, 0xd9, 0x03, 0x61]), opts)
            .expect("read_msgpack")
            .into_iter()
            .collect();

        assert_eq!(values.len(), 2);
        assert!(matches!(&values[1], Value::Error { .. }), "got {values:?}");
    }

    #[test]
    fn objects_error_on_truncated_container() {
        let opts = Opts {
            span: Span::test_data(),
            objects: true,
            signals: Signals::empty(),
        };
        let values: Vec<Value> = read_msgpack(Cursor::new(vec![0x92, 0x01]), opts)
            .expect("read_msgpack")
            .into_iter()
            .collect();

        assert_eq!(values.len(), 1);
        assert!(matches!(&values[0], Value::Error { .. }), "got {values:?}");
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromMsgpack)
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(ToMsgpack {}));
            working_set.add_decl(Box::new(FromMsgpack {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(MetadataSet {}));
            working_set.add_decl(Box::new(Reject {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = "{a: 1 b: 2} | to msgpack | metadata set --path-columns [name] | from msgpack | metadata | reject span | $in";
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_record(
                record!("path_columns" => Value::test_list(vec![Value::test_string("name")]))
            ),
            result.expect("There should be a result")
        )
    }

    #[test]
    fn truncated_str32_and_bin32_return_unexpected_eof() {
        let span = Span::test_data();
        // Str32 declaring u32::MAX bytes with no payload
        let mut str_input = Cursor::new(vec![0xdb, 0xff, 0xff, 0xff, 0xff]);
        let err = read_value(&mut str_input, span, 0).expect_err("truncated Str32 must error");
        assert!(matches!(
            err,
            ReadError::Io(ref io_err, _) if io_err.kind() == ErrorKind::UnexpectedEof
        ));

        // Bin32 declaring u32::MAX bytes with no payload
        let mut bin_input = Cursor::new(vec![0xc6, 0xff, 0xff, 0xff, 0xff]);
        let err = read_value(&mut bin_input, span, 0).expect_err("truncated Bin32 must error");
        assert!(matches!(
            err,
            ReadError::Io(ref io_err, _) if io_err.kind() == ErrorKind::UnexpectedEof
        ));

        // Partial Str32 payload shorter than declared length still returns UnexpectedEof
        let mut partial_str = vec![0xdb, 0x00, 0x00, 0x00, 0x64];
        partial_str.extend_from_slice(b"test");
        let err = read_value(&mut Cursor::new(partial_str), span, 0)
            .expect_err("partial Str32 must error");
        assert!(matches!(
            err,
            ReadError::Io(ref io_err, _) if io_err.kind() == ErrorKind::UnexpectedEof
        ));
    }

    #[test]
    fn str32_and_bin32_decode_across_prealloc_cap() {
        let span = Span::test_data();
        for len in [0, MAX_PREALLOC_BYTES, MAX_PREALLOC_BYTES + 1024] {
            let len_bytes = (len as u32).to_be_bytes();

            let mut str_payload = Vec::with_capacity(5 + len);
            str_payload.push(0xdb);
            str_payload.extend_from_slice(&len_bytes);
            str_payload.resize(5 + len, b'a');
            let decoded = read_value(&mut Cursor::new(str_payload), span, 0)
                .expect("valid Str32 should decode");
            assert_eq!(decoded.as_str().expect("string").len(), len);

            let mut bin_payload = Vec::with_capacity(5 + len);
            bin_payload.push(0xc6);
            bin_payload.extend_from_slice(&len_bytes);
            bin_payload.resize(5 + len, 0x5a);
            let decoded = read_value(&mut Cursor::new(bin_payload), span, 0)
                .expect("valid Bin32 should decode");
            assert_eq!(decoded.as_binary().expect("binary").len(), len);
        }
    }
}
