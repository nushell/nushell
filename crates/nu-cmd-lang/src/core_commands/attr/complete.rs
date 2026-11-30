use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrComplete;

impl Command for AttrComplete {
    fn name(&self) -> &str {
        "attr complete"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr complete")
            .input_output_type(Type::Nothing, Type::String)
            .allow_variants_without_examples(true)
            .param(Parameter::Required(
                PositionalArg::new("completer", SyntaxShape::String)
                    .desc("Name of the completion command.")
                    .completion(Completion::Builtin(BuiltinCompletion::Command {
                        internal_only: true,
                    })),
            ))
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute for using another command as a completion source for all arguments."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let arg: Spanned<String> = call.req(engine_state, stack, 0)?;
        run_impl(arg)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let arg: Spanned<String> = call.req_const(working_set, stack, 0)?;
        run_impl(arg)
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Use another command as completion source.",
                example: r#"def complete-foo [token: record] {
    [bar baz qux spam eggs] | where $it != $token.text
}
@complete "complete-foo"
def foo [...args] { $args }"#,
                result: None,
            },
            Example {
                description: "Attach a completer and check the command still runs.",
                example: "\
                def complete-foo [token: record] { [bar baz] }\n\
                @complete \"complete-foo\"\n\
                def foo [...args] { $args | length }\n\
                foo x y\
            ",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "Complete a single typed argument.",
                example: "\
                def complete-foo [token: record] { [bar baz] }\n\
                @complete \"complete-foo\"\n\
                def foo [arg: string] { $arg }\n\
                foo bar\
            ",
                result: Some(Value::test_string("bar")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(AttrComplete)
    }

    #[test]
    fn test_examples_external() -> nu_test_support::Result {
        nu_test_support::test().examples(AttrCompleteExternal)
    }
}

fn run_impl(Spanned { item, span }: Spanned<String>) -> Result<PipelineData, ShellError> {
    Ok(Value::string(item, span).into_pipeline_data())
}

#[derive(Clone)]
pub struct AttrCompleteExternal;

impl Command for AttrCompleteExternal {
    fn name(&self) -> &str {
        "attr complete external"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr complete external")
            .input_output_type(Type::Nothing, Type::Nothing)
            .allow_variants_without_examples(true)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute for enabling use of the external completer for internal commands."
    }

    fn run(
        &self,
        _: &EngineState,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::empty())
    }

    fn run_const(
        &self,
        _: &StateWorkingSet,
        _: &mut Stack,
        _: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::empty())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Use the external completer for a wrapper command.",
                example: "\
                @complete external\n\
                def --wrapped jc [...args] {\n    \
                    ^jc ...$args | from json\n\
                }\
            ",
                result: None,
            },
            Example {
                description: "Let a wrapper join its arguments and call it.",
                example: "\
                @complete external\n\
                def my-cmd [...args] { $args | str join \",\" }\n\
                my-cmd a b\
            ",
                result: Some(Value::test_string("a,b")),
            },
            Example {
                description: "Count the arguments a wrapped command receives.",
                example: "\
                @complete external\n\
                def count-args [...args] { $args | length }\n\
                count-args x y z\
            ",
                result: Some(Value::test_int(3)),
            },
        ]
    }
}

/// Attribute for attaching declarative completion rules (`where { ... }`, slot domains) to a command.
#[derive(Clone)]
pub struct AttrCompleteSpec;

impl Command for AttrCompleteSpec {
    fn name(&self) -> &str {
        "attr complete spec"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr complete spec")
            .input_output_type(Type::Nothing, Type::String)
            .allow_variants_without_examples(true)
            .required(
                "spec",
                SyntaxShape::String,
                "Declarative completion rules and slot overrides.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attach declarative completion rules and domain refinements to a command definition."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let arg: Spanned<String> = call.req(engine_state, stack, 0)?;
        run_impl(arg)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let arg: Spanned<String> = call.req_const(working_set, stack, 0)?;
        run_impl(arg)
    }

    fn is_const(&self) -> bool {
        true
    }
}
