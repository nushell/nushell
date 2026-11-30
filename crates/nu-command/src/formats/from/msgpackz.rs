use nu_protocol::Effect;
use std::io::Cursor;

use nu_engine::command_prelude::*;

use super::msgpack::{Opts, read_msgpack};

const BUFFER_SIZE: usize = 65536;

#[derive(Clone)]
pub struct FromMsgpackz;

impl Command for FromMsgpackz {
    fn name(&self) -> &str {
        "from msgpackz"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .effect(Effect::Const)
            .input_output_type(Type::Binary, Type::Any)
            .switch("objects", "Read multiple objects from input.", None)
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Convert brotli-compressed MessagePack data into Nu values."
    }

    fn extra_description(&self) -> &str {
        "This is the format used by the plugin registry file ($nu.plugin-path)."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Decompress and decode a record produced by `to msgpackz`.",
                example: "{a: 1, b: [2 3]} | to msgpackz | from msgpackz",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(1),
                    "b" => Value::test_list(vec![Value::test_int(2), Value::test_int(3)]),
                })),
            },
            Example {
                description: "Round-trip a list through brotli-compressed MessagePack.",
                example: "[1 2 3] | to msgpackz | from msgpackz",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3),
                ])),
            },
            Example {
                description: "Decode data compressed with a non-default quality level.",
                example: "{name: nushell} | to msgpackz --quality 5 | from msgpackz | get name",
                result: Some(Value::test_string("nushell")),
            },
            Example {
                description: "Read a compressed MessagePack stream as a list of objects.",
                example: "{a: 1} | to msgpackz | from msgpackz --objects",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "a" => Value::test_int(1),
                })])),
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
        let span = input.span().unwrap_or(call.head);
        let objects = call.has_flag(engine_state, stack, "objects")?;
        let opts = Opts {
            span,
            objects,
            signals: engine_state.signals().clone(),
        };
        let metadata = input.take_metadata().map(|md| md.with_content_type(None));
        let out = match input {
            // Deserialize from a byte buffer
            PipelineData::Value(Value::Binary { val: bytes, .. }, _) => {
                let reader = brotli::Decompressor::new(Cursor::new(bytes), BUFFER_SIZE);
                read_msgpack(reader, opts)
            }
            // Deserialize from a raw stream directly without having to collect it
            PipelineData::ByteStream(stream, ..) => {
                let span = stream.span();
                if let Some(reader) = stream.reader() {
                    let reader = brotli::Decompressor::new(reader, BUFFER_SIZE);
                    read_msgpack(reader, opts)
                } else {
                    Err(ShellError::PipelineMismatch {
                        exp_input_type: "binary or byte stream".into(),
                        dst_span: call.head,
                        src_span: span,
                    })
                }
            }
            _ => Err(ShellError::PipelineMismatch {
                exp_input_type: "binary or byte stream".into(),
                dst_span: call.head,
                src_span: span,
            }),
        };
        out.map(|pd| pd.set_metadata(metadata))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromMsgpackz)
    }
}
