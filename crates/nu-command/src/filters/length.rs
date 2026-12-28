#[cfg(feature = "sqlite")]
use crate::database::QueryPlan;
use crate::math::utils::ensure_bounded;
use nu_engine::command_prelude::*;
use nu_protocol::{Range, shell_error::bridge::ShellErrorBridge};
use std::io::Read;

#[derive(Clone)]
pub struct Length;

impl Command for Length {
    fn name(&self) -> &str {
        "length"
    }

    fn description(&self) -> &str {
        "Count the number of items in an input list or range, rows in a table, or bytes in binary data."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("length")
            .input_output_types(vec![
                (Type::List(Box::new(Type::Any)), Type::Int),
                // Takes a range itself, so a range is counted without iterating it.
                (Type::Range, Type::Int),
                (Type::Binary, Type::Int),
                (Type::Nothing, Type::Int),
                #[cfg(feature = "sqlite")]
                (Type::Custom("SQLiteQueryBuilder".into()), Type::Int),
            ])
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["count", "size", "wc"]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        length_row(call, input)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Count the number of items in a list",
                example: "[1 2 3 4 5] | length",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Count the number of items in a range",
                example: "1..10 | length",
                result: Some(Value::test_int(10)),
            },
            Example {
                description: "Count the number of rows in a table",
                example: "[{a:1 b:2}, {a:2 b:3}] | length",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Count the number of bytes in binary data",
                example: "0x[01 02] | length",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Count the length a null value",
                example: "null | length",
                result: Some(Value::test_int(0)),
            },
        ]
    }
}

fn length_row(call: &Call, input: PipelineData) -> Result<PipelineData, ShellError> {
    let span = input.span().unwrap_or(call.head);

    #[cfg(feature = "sqlite")]
    // Pushdown optimization: handle 'length' via QueryPlan using COUNT(*)
    if let PipelineData::Value(Value::Custom { val, .. }, ..) = &input
        && let Some(plan) = QueryPlan::try_from_any(val.as_any())
    {
        let count = plan.count(call.head)?;
        return Ok(Value::int(count, call.head).into_pipeline_data());
    }

    match input {
        PipelineData::Empty | PipelineData::Value(Value::Nothing { .. }, ..) => {
            Ok(Value::int(0, call.head).into_pipeline_data())
        }
        PipelineData::Value(Value::Binary { val, .. }, ..) => {
            Ok(Value::int(val.len() as i64, call.head).into_pipeline_data())
        }
        #[cfg(feature = "sqlite")]
        PipelineData::Value(
            Value::Custom {
                val, internal_span, ..
            },
            ..,
        ) => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "list, table, binary, and nothing".into(),
            wrong_type: val.type_name(),
            dst_span: call.head,
            src_span: internal_span,
        }),
        PipelineData::Value(Value::List { vals, .. }, ..) => {
            Ok(Value::int(vals.len() as i64, call.head).into_pipeline_data())
        }
        PipelineData::Value(Value::Range { val, .. }, ..) => {
            ensure_bounded(&val, span, call.head)?;
            // Iterating a range stops after its `item_count` items.
            let count = match *val {
                Range::IntRange(range) => range.item_count(),
                Range::FloatRange(range) => range.item_count().map_or(0, u128::from),
            };
            let count = i64::try_from(count).map_err(|_| ShellError::OperatorOverflow {
                msg: "the range has more items than an int can hold".into(),
                span,
                help: None,
            })?;
            Ok(Value::int(count, call.head).into_pipeline_data())
        }
        PipelineData::ListStream(stream, ..) => {
            let mut count = 0;
            for value in stream {
                // Propagate error values instead of silently counting them (see #18928).
                value.unwrap_error()?;
                count += 1;
            }
            Ok(Value::int(count, call.head).into_pipeline_data())
        }
        PipelineData::ByteStream(stream, ..) if stream.type_().is_binary_coercible() => {
            Ok(Value::int(
                match stream.reader() {
                    Some(r) => r
                        .bytes()
                        .try_fold(0, |count, byte| byte.map(|_| count + 1))
                        .map_err(|err| ShellErrorBridge::unpack(err, span))?,
                    None => 0,
                },
                call.head,
            )
            .into_pipeline_data())
        }
        _ => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "list, table, range, binary, and nothing".into(),
            wrong_type: input.get_type().to_string(),
            dst_span: call.head,
            src_span: span,
        }),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Length)
    }
}
