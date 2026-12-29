use nu_engine::command_prelude::*;
use nu_protocol::{FromValue, engine::named_flags::call_has_flag};

#[derive(Clone)]
pub struct ToJson;

impl Command for ToJson {
    fn name(&self) -> &str {
        "to json"
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::Nothing
    }

    fn signature(&self) -> Signature {
        Signature::build("to json")
            .input_output_types(vec![(Type::Any, Type::String)])
            .switch(
                "raw",
                "Remove all of the whitespace and trailing line ending.",
                Some('r'),
            )
            .named(
                "indent",
                SyntaxShape::Number,
                "Specify indentation width.",
                Some('i'),
            )
            .named(
                "tabs",
                SyntaxShape::Number,
                "Specify indentation tab quantity.",
                Some('t'),
            )
            .switch(
                "serialize",
                "Serialize nushell types that cannot be deserialized.",
                Some('s'),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Converts table data into JSON text."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        if call.has_flag_const(working_set, stack, "serialize")? {
            input = super::resolve_const_closures(working_set, input, call.head)?;
        }
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let raw = call_has_flag(call, stack, self, "raw")?;
        let use_tabs = call.get_flag(engine_state, stack, "tabs")?;
        let indent = call.get_flag(engine_state, stack, "indent")?;
        let serialize_types = call_has_flag(call, stack, self, "serialize")?;

        let span = call.head;
        let mut metadata = input
            .take_metadata()
            .and_then(|md| md.for_collect())
            .unwrap_or_default();
        // The JSON output is a new value, so a KDL format hint no longer describes it.
        crate::formats::kdl::KdlMetadata::clear(&mut metadata);
        let metadata = metadata.with_content_type(Some(mime::APPLICATION_JSON.to_string()));
        // allow ranges to expand and turn into array
        let input = input.try_expand_range()?;
        let value = input.into_value(span)?;
        // Serialize straight from the nushell value, without a JSON value tree in between.
        let json_result =
            nu_json::write_nu_value(&value, serialize_types.then_some(engine_state), |json| {
                if raw {
                    nu_json::to_string_raw(json)
                } else if let Some(tab_count) = use_tabs {
                    nu_json::to_string_with_tab_indentation(json, tab_count)
                } else if let Some(indent) = indent {
                    nu_json::to_string_with_indent(json, indent)
                } else {
                    nu_json::to_string(json)
                }
            })
            .map_err(|err| closure_error(err, span, value.span()))?;

        match json_result {
            Ok(serde_json_string) => {
                let res = Value::string(serde_json_string, span);
                Ok(PipelineData::value(res, Some(metadata)))
            }
            _ => Err(ShellError::CantConvert {
                to_type: "JSON".into(),
                from_type: value.get_type().to_string(),
                span,
                help: None,
            }),
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs a JSON string, with default indentation, representing the contents of this table.",
                example: "[a b c] | to json",
                result: Some(Value::test_string("[\n  \"a\",\n  \"b\",\n  \"c\"\n]")),
            },
            Example {
                description: "Outputs a JSON string, with 4-space indentation, representing the contents of this table.",
                example: "[Joe Bob Sam] | to json --indent 4",
                result: Some(Value::test_string(
                    "[\n    \"Joe\",\n    \"Bob\",\n    \"Sam\"\n]",
                )),
            },
            Example {
                description: "Outputs an unformatted JSON string representing the contents of this table.",
                example: "[1 2 3] | to json -r",
                result: Some(Value::test_string("[1,2,3]")),
            },
            Example {
                description: "Outputs a JSON string indented with tabs.",
                example: "{a: {b: 1}} | to json --tabs 1",
                result: Some(Value::test_string("{\n\t\"a\": {\n\t\t\"b\": 1\n\t}\n}")),
            },
            Example {
                description: "Serialize a value that has no JSON equivalent, such as a closure.",
                example: "{f: {|| 1 + 1}} | to json --serialize",
                result: Some(Value::test_string("{\n  \"f\": \"{|| 1 + 1}\"\n}")),
            },
        ]
    }
}

pub fn value_to_json_value(
    engine_state: &EngineState,
    v: Value,
    call_span: Span,
    serialize_types: bool,
) -> Result<nu_json::Value, ShellError> {
    let value_span = v.span();
    match serialize_types {
        false => nu_json::Value::from_value(v),
        true => nu_json::Value::from_value_serialized(v, engine_state),
    }
    .map_err(|err| closure_error(err, call_span, value_span))
}

/// Explains the error for a closure met without `--serialize`; other errors pass through.
fn closure_error(err: ShellError, call_span: Span, value_span: Span) -> ShellError {
    match err {
        ShellError::CantConvert { from_type, .. } if from_type == "closure" => {
            ShellError::UnsupportedInput {
                msg: "closures are currently not deserializable (use --serialize to serialize as a string)".into(),
                input: "value originates from here".into(),
                msg_span: call_span,
                input_span: value_span,
            }
        }
        err => err,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ToJson)
    }
}
