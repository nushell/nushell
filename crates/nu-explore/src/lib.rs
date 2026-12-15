#![doc = include_str!("../README.md")]
mod default_context;
mod explore;
mod explore_config;
mod explore_regex;
pub mod style;

pub use default_context::add_explore_context;
pub use explore::{Explore, ExploreConfig};
pub use explore_regex::ExploreRegex;

#[cfg(test)]
mod tests {
    use super::*;
    use nu_engine::eval_block;
    use nu_parser::parse;
    use nu_protocol::{
        PipelineData, ShellError,
        debugger::WithoutDebug,
        engine::{EngineState, Stack, StateWorkingSet},
    };

    fn eval_explore(
        engine_state: &mut EngineState,
        stack: &mut Stack,
        code: &str,
    ) -> Result<PipelineData, ShellError> {
        let mut working_set = StateWorkingSet::new(engine_state);
        let block = parse(&mut working_set, None, code.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "parse errors for `{code}`: {:?}",
            working_set.parse_errors
        );
        engine_state
            .merge_delta(working_set.render())
            .expect("delta merges");
        eval_block::<WithoutDebug>(engine_state, stack, &block, PipelineData::empty())
            .map(|p| p.body)
    }

    #[test]
    fn explore_tui_commands_reject_suppressed_stdin_stack() {
        for code in ["explore", "explore regex", "explore config"] {
            let mut engine_state = add_explore_context(EngineState::new());
            let mut stack = Stack::new().suppress_stdin();

            let err = eval_explore(&mut engine_state, &mut stack, code)
                .expect_err(&format!("`{code}` must decline when suppress_stdin is set"));
            let msg = err.to_string();
            assert!(
                msg.contains("Interactive input is unavailable in this context"),
                "expected require_stdin error for `{code}`, got: {msg}"
            );
        }
    }

    #[test]
    fn explore_config_tree_routes_output_to_job_output_when_editor_owned() {
        let mut engine_state = add_explore_context(EngineState::new());
        engine_state.set_editor_owned_output(true);
        engine_state.job_output.hold_for_test();
        let mut stack = Stack::new().suppress_output().suppress_stdin();

        eval_explore(
            &mut engine_state,
            &mut stack,
            r#"'{"alpha": 1, "beta": true}' | explore config --tree"#,
        )
        .expect("explore config --tree should succeed on detached stack");

        let drained = engine_state
            .job_output
            .drain()
            .expect("tree output should route to job_output");
        assert!(
            drained.contains("alpha: 1") && drained.contains("beta: true"),
            "unexpected tree output: {drained:?}"
        );
    }
}
