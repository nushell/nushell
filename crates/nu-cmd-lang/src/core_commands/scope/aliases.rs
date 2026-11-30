use nu_engine::{command_prelude::*, scope::ScopeData};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct ScopeAliases;

impl Command for ScopeAliases {
    fn name(&self) -> &str {
        "scope aliases"
    }

    fn signature(&self) -> Signature {
        Signature::build("scope aliases")
            .effect(Effect::Reads)
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .allow_variants_without_examples(true)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Output info on the aliases in the current scope."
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
        Ok(Value::list(scope_data.collect_aliases(head), head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show the aliases in the current scope.",
                example: "scope aliases",
                result: None,
            },
            Example {
                description: "Look up the expansion of a specific alias.",
                example: "alias ll = ls -l; scope aliases | where name == ll | get expansion | first",
                result: Some(Value::test_string("ls -l")),
            },
            Example {
                description: "Count the aliases defined so far.",
                example: "alias ll = ls -l; alias gs = git status; scope aliases | length",
                result: Some(Value::test_int(2)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ScopeAliases)
    }
}
