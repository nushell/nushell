use nu_engine::{command_prelude::*, scope::ScopeData};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct ScopeExterns;

impl Command for ScopeExterns {
    fn name(&self) -> &str {
        "scope externs"
    }

    fn signature(&self) -> Signature {
        Signature::build("scope externs")
            .effect(Effect::Reads)
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .allow_variants_without_examples(true)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Output info on the known externals in the current scope."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let mut scope_data = ScopeData::new(engine_state, stack);
        scope_data.populate_decls();
        Ok(Value::list(scope_data.collect_externs(head), head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show the known externals in the current scope.",
                example: "scope externs",
                result: None,
            },
            Example {
                description: "Look up a declared external by name.",
                example: "extern grep [pattern: string]; scope externs | where name == grep | get name | first",
                result: Some(Value::test_string("grep")),
            },
            Example {
                description: "Find an external signature that contains a space.",
                example: r#"extern "git status" [--short(-s)]; scope externs | where name == "git status" | get name | first"#,
                result: Some(Value::test_string("git status")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ScopeExterns)
    }
}
