use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Query;

impl Command for Query {
    fn name(&self) -> &str {
        "query"
    }

    fn signature(&self) -> Signature {
        Signature::build("query")
            .category(Category::Database)
            .input_output_types(vec![(Type::Nothing, Type::String)])
    }

    fn description(&self) -> &str {
        "Various commands for querying databases."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Run a SQL query against the in-memory SQLite database.",
                r#"stor open | query db "SELECT 1 AS one""#,
                vec![test_record! { "one" => 1 }],
            ),
            Example::with_result(
                "Select several columns in one query.",
                r#"stor open | query db "SELECT 1 AS one, 2 AS two""#,
                vec![test_record! { "one" => 1, "two" => 2 }],
            ),
            Example::with_result(
                "Pass a named parameter to the query.",
                r#"stor open | query db "SELECT :n AS n" -p {n: 42}"#,
                vec![test_record! { "n" => 42 }],
            ),
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> std::result::Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
}
