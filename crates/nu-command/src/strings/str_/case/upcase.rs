use nu_engine::command_prelude::*;
use nu_protocol::Effect;
use nu_protocol::{DeprecationEntry, DeprecationType, ReportMode};

#[derive(Clone)]
pub struct StrUpcase;

impl Command for StrUpcase {
    fn name(&self) -> &str {
        "str upcase"
    }

    fn signature(&self) -> Signature {
        Signature::build("str upcase")
            .effect(Effect::Const)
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
                "For a data structure input, convert strings at the given cell paths.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Convert text to uppercase."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["uppercase", "upper case", "upper-case"]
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
        operate(engine_state, call, input, column_paths)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let column_paths: Vec<CellPath> = call.rest_const(working_set, stack, 0)?;
        operate(working_set.permanent(), call, input, column_paths)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Upcase contents.",
                example: "'nu' | str upcase",
                result: Some(Value::test_string("NU")),
            },
            Example {
                description: "Upcase every string in a list.",
                example: "['a' 'b'] | str upcase",
                result: Some(Value::test_list(vec![
                    Value::test_string("A"),
                    Value::test_string("B"),
                ])),
            },
            Example {
                description: "Upcase a field in a record using a cell path.",
                example: "{name: 'nu'} | str upcase name",
                result: Some(Value::test_record(record! {
                    "name" => Value::test_string("NU"),
                })),
            },
        ]
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        vec![DeprecationEntry {
            ty: DeprecationType::Command,
            report_mode: ReportMode::FirstUse,
            since: Some("0.114.0".into()),
            expected_removal: None,
            help: Some("Use `str uppercase` instead.".into()),
        }]
    }
}

#[derive(Clone)]
pub struct StrUppercase;

impl Command for StrUppercase {
    fn name(&self) -> &str {
        "str uppercase"
    }

    fn signature(&self) -> Signature {
        Signature::build("str uppercase")
            .effect(Effect::Const)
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
                "For a data structure input, convert strings at the given cell paths.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Convert text to uppercase."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["upcase"]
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
        operate(engine_state, call, input, column_paths)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let column_paths: Vec<CellPath> = call.rest_const(working_set, stack, 0)?;
        operate(working_set.permanent(), call, input, column_paths)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Uppercase contents.",
                example: "'nu' | str uppercase",
                result: Some(Value::test_string("NU")),
            },
            Example {
                description: "Uppercase every string in a list.",
                example: "['a' 'b'] | str uppercase",
                result: Some(Value::test_list(vec![
                    Value::test_string("A"),
                    Value::test_string("B"),
                ])),
            },
            Example {
                description: "Uppercase a field in a record using a cell path.",
                example: "{name: 'nu'} | str uppercase name",
                result: Some(Value::test_record(record! {
                    "name" => Value::test_string("NU"),
                })),
            },
        ]
    }
}

fn operate(
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
    column_paths: Vec<CellPath>,
) -> Result<PipelineData, ShellError> {
    let head = call.head;
    input.map(
        move |v| {
            if column_paths.is_empty() {
                action(&v, head)
            } else {
                let mut ret = v;
                for path in &column_paths {
                    let r =
                        ret.update_cell_path(&path.members, Box::new(move |old| action(old, head)));
                    if let Err(error) = r {
                        return Value::error(error, head);
                    }
                }
                ret
            }
        },
        engine_state.signals(),
    )
}

fn action(input: &Value, head: Span) -> Value {
    match input {
        Value::String { val: s, .. } => Value::string(s.to_uppercase(), head),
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
mod tests {
    use super::*;

    #[test]
    fn test_upcase_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrUpcase)
    }

    #[test]
    fn test_uppercase_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrUppercase)
    }

    #[test]
    fn upcases() {
        let word = Value::test_string("andres");

        let actual = action(&word, Span::test_data());
        let expected = Value::test_string("ANDRES");
        assert_eq!(actual, expected);
    }
}
