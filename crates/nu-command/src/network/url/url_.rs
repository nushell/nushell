use nu_engine::{command_prelude::*, get_full_help};

#[derive(Clone)]
pub struct Url;

impl Command for Url {
    fn name(&self) -> &str {
        "url"
    }

    fn signature(&self) -> Signature {
        Signature::build("url")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .category(Category::Network)
    }

    fn description(&self) -> &str {
        "Various commands for working with URLs."
    }

    fn extra_description(&self) -> &str {
        "You must use one of the following subcommands. Using this command as-is will only produce this help message."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["network", "parse"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Parse a URL and read its host.",
                "'https://example.com/path' | url parse | get host",
                "example.com",
            ),
            Example::with_result(
                "Build a URL from a record.",
                "{scheme: https, host: example.com, path: /a} | url join",
                "https://example.com/a",
            ),
            Example::with_result(
                "Build a query string from a record.",
                "{page: 1, q: 'a b'} | url build-query",
                "page=1&q=a+b",
            ),
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
}
