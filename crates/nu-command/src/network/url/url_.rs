use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct Url;

impl Command for Url {
    fn name(&self) -> &str {
        "url"
    }

    fn signature(&self) -> Signature {
        Signature::build("url")
            .effect(Effect::Const)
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
            Example {
                description: "Parse a URL and read its host.",
                example: "'https://example.com/path' | url parse | get host",
                result: Some(Value::test_string("example.com")),
            },
            Example {
                description: "Build a URL from a record.",
                example: "{scheme: https, host: example.com, path: /a} | url join",
                result: Some(Value::test_string("https://example.com/a")),
            },
            Example {
                description: "Build a query string from a record.",
                example: "{page: 1, q: 'a b'} | url build-query",
                result: Some(Value::test_string("page=1&q=a+b")),
            },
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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Url)
    }
}
