use nu_engine::{command_prelude::*, scope::ScopeData};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct ScopeEngineStats;

impl Command for ScopeEngineStats {
    fn name(&self) -> &str {
        "scope engine-stats"
    }

    fn signature(&self) -> Signature {
        Signature::build("scope engine-stats")
            .effect(Effect::Reads)
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .allow_variants_without_examples(true)
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Output stats on the engine in the current state, including interactive last-result size info."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;

        let scope_data = ScopeData::new(engine_state, stack);

        Ok(scope_data.collect_engine_state(span).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show the stats on the current engine state (includes last_result size limit and memory use).",
                example: "scope engine-stats",
                result: None,
            },
            Example {
                description: "Count the fields reported by the engine.",
                example: "scope engine-stats | columns | length",
                result: Some(Value::test_int(7)),
            },
            Example {
                description: "Check that the engine has declared any commands.",
                example: "(scope engine-stats).num_decls > 0",
                result: Some(Value::test_bool(true)),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ScopeEngineStats)
    }
}
