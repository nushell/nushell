use super::utils::wrap_error_with_input;
use nu_engine::{ClosureEval, command_prelude::*};
use nu_protocol::engine::Closure;
use nu_protocol::{Effect, Follows, Handed};

#[derive(Clone)]
pub struct Items;

impl Command for Items {
    fn name(&self) -> &str {
        "items"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .effect(Effect::Const)
            .follows(Follows::Each)
            .handed(Handed::Item)
            .input_output_types(vec![(Type::record(), Type::Any)])
            .required(
                "closure",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any, SyntaxShape::Any])),
                "The closure to run.",
            )
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Given a record, iterate on each pair of column name and associated value."
    }

    fn extra_description(&self) -> &str {
        "This is a fusion of `columns`, `values` and `each`."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let closure: Closure = call.req(engine_state, stack, 0)?;

        let metadata = input.take_metadata();
        match input {
            PipelineData::Empty => Ok(PipelineData::empty()),
            PipelineData::Value(value, ..) => {
                let span = value.span();
                match value {
                    Value::Record { val, .. } => {
                        let mut closure = ClosureEval::try_new(engine_state, stack, closure, head)?;
                        Ok(val
                            .into_owned()
                            .into_iter()
                            .map_while(move |(col, val)| {
                                let result = closure
                                    .add_arg(Value::string(col, span))
                                    .and_then(|closure| closure.add_arg(val))
                                    .and_then(|closure| {
                                        closure.run_with_input(PipelineData::empty())
                                    })
                                    .and_then(|data| data.into_value(head));

                                match result {
                                    Ok(value) => Some(value),
                                    Err(err) => {
                                        let err = wrap_error_with_input(err, false, span);
                                        Some(Value::error(err, head))
                                    }
                                }
                            })
                            .into_pipeline_data(head, engine_state.signals().clone()))
                    }
                    Value::Error { error, .. } => Err(*error),
                    other => Err(ShellError::OnlySupportsThisInputType {
                        exp_input_type: "record".into(),
                        wrong_type: other.get_type().to_string(),
                        dst_span: head,
                        src_span: other.span(),
                    }),
                }
            }
            PipelineData::ListStream(stream, ..) => Err(ShellError::OnlySupportsThisInputType {
                exp_input_type: "record".into(),
                wrong_type: "stream".into(),
                dst_span: call.head,
                src_span: stream.span(),
            }),
            PipelineData::ByteStream(stream, ..) => Err(ShellError::OnlySupportsThisInputType {
                exp_input_type: "record".into(),
                wrong_type: stream.type_().describe().into(),
                dst_span: call.head,
                src_span: stream.span(),
            }),
        }
        .map(|data| data.set_metadata(metadata))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "{ new: york, san: francisco } | items {|key, value| echo $'($key) ($value)' }",
                description: "Iterate over each key-value pair of a record",
                result: Some(Value::list(
                    vec![
                        Value::test_string("new york"),
                        Value::test_string("san francisco"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                example: "{ a: 1, b: 2 } | items {|_, value| $value * 10 }",
                description: "Transform the values of a record",
                result: Some(Value::test_list(vec![
                    Value::test_int(10),
                    Value::test_int(20),
                ])),
            },
            Example {
                example: "{ name: nushell, version: 1 } | items {|key, _| $key }",
                description: "Collect the keys of a record",
                result: Some(Value::test_list(vec![
                    Value::test_string("name"),
                    Value::test_string("version"),
                ])),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Items)
    }
}
