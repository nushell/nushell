use nu_cmd_base::input_handler::{CellPathOnlyArgs, operate};
use nu_engine::CallExt;
use nu_protocol::{
    Category, Example, PipelineData, ShellError, Signature, Span, SyntaxShape, Type, Value,
    ast::CellPath,
    engine::{Call, Command, EngineState, Stack, StateWorkingSet},
    record,
};

#[derive(Clone)]
pub struct StrEscapeRegex;

impl Command for StrEscapeRegex {
    fn name(&self) -> &str {
        "str escape-regex"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![
                (Type::String, Type::String),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::String)),
                ),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, escape strings at the given cell paths.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Escapes special characters in the input string with '\\'."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let column_paths: Vec<CellPath> = call.rest(engine_state, stack, 0)?;
        let args = CellPathOnlyArgs::from(column_paths);
        operate(action, args, input, call.head, engine_state.signals())
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let column_paths: Vec<CellPath> = call.rest_const(stack, 0)?;
        let args = CellPathOnlyArgs::from(column_paths);
        operate(
            action,
            args,
            input,
            call.head,
            working_set.permanent().signals(),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Escape dots in an IP address.",
                example: "'192.168.1.1' | str escape-regex",
                result: Some(Value::test_string("192\\.168\\.1\\.1")),
            },
            Example {
                description: "Escape a list of strings containing special characters.",
                example: "['(abc)', '1 + 1'] | str escape-regex",
                result: Some(Value::test_list(vec![
                    Value::test_string("\\(abc\\)"),
                    Value::test_string("1 \\+ 1"),
                ])),
            },
            Example {
                description: "Escape characters in a specific column of a table.",
                example: "[[pattern]; ['find.me'] ['(group)']] | str escape-regex pattern",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! { "pattern" => Value::test_string("find\\.me") }),
                    Value::test_record(record! { "pattern" => Value::test_string("\\(group\\)") }),
                ])),
            },
        ]
    }
}

fn action(input: &Value, _args: &CellPathOnlyArgs, head: Span) -> Value {
    match input {
        Value::String { val, .. } => Value::string(fancy_regex::escape(val), head),
        Value::Error { .. } => input.clone(),
        _ => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "string".into(),
                wrong_type: input.get_type().to_string(),
                dst_span: head,
                src_span: input.span(),
            },
            head,
        ),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrEscapeRegex)
    }
}
