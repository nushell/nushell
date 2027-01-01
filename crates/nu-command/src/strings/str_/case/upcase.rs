use nu_engine::command_prelude::*;
use nu_protocol::{DeprecationEntry, DeprecationType, ReportMode};

#[derive(Clone)]
pub struct StrUpcase;

impl Command for StrUpcase {
    fn name(&self) -> &str {
        "str upcase"
    }

    fn signature(&self) -> Signature {
        Signature::build("str upcase")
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
        let cell_paths = call.rest(engine_state, stack, 0)?;
        let signals = engine_state.signals();
        super::operate(call, input, cell_paths, signals, &str::to_uppercase)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_paths = call.rest_const(stack, 0)?;
        let signals = working_set.permanent().signals();
        super::operate(call, input, cell_paths, signals, &str::to_uppercase)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Upcase contents.",
            example: "'nu' | str upcase",
            result: Some(Value::test_string("NU")),
        }]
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
        let cell_paths = call.rest(engine_state, stack, 0)?;
        let signals = engine_state.signals();
        super::operate(call, input, cell_paths, signals, &str::to_uppercase)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let cell_paths = call.rest_const(stack, 0)?;
        let signals = working_set.permanent().signals();
        super::operate(call, input, cell_paths, signals, &str::to_uppercase)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Uppercase contents.",
            example: "'nu' | str uppercase",
            result: Some(Value::test_string("NU")),
        }]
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
}
