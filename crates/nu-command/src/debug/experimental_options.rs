use nu_engine::command_prelude::*;
use nu_experimental::Status;

#[derive(Clone)]
pub struct DebugExperimentalOptions;

impl Command for DebugExperimentalOptions {
    fn name(&self) -> &str {
        "debug experimental-options"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_type(
                Type::Nothing,
                Type::Table(
                    vec![
                        (String::from("identifier"), Type::String),
                        (String::from("enabled"), Type::Bool),
                        (String::from("status"), Type::String),
                        (String::from("description"), Type::String),
                        (String::from("since"), Type::String),
                        (String::from("issue"), Type::String),
                    ]
                    .into(),
                ),
            )
            .category(Category::Debug)
    }

    fn description(&self) -> &str {
        "Show all experimental options."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(PipelineData::value(
            Value::list(
                nu_experimental::ALL
                    .iter()
                    .map(|option| {
                        Value::record(
                            nu_protocol::record! {
                                "identifier" => Value::string(option.identifier(), call.head),
                                "enabled" => Value::bool(option.get(), call.head),
                                "status" => Value::string(match option.status() {
                                    Status::OptIn => "opt-in",
                                    Status::OptOut => "opt-out",
                                    Status::DeprecatedDiscard => "deprecated-discard",
                                    Status::DeprecatedDefault => "deprecated-default"
                                }, call.head),
                                "description" => Value::string(option.description(), call.head),
                                "since" => Value::string({
                                    let (major, minor, patch) = option.since();
                                    format!("{major}.{minor}.{patch}")
                                }, call.head),
                                "issue" => Value::string(option.issue_url(), call.head)
                            },
                            call.head,
                        )
                    })
                    .collect(),
                call.head,
            ),
            None,
        ))
    }

    fn examples(&self) -> Vec<Example<'static>> {
        vec![
            Example {
                description: "Show the shape of the experimental options table.",
                example: "debug experimental-options | describe",
                result: Some(Value::test_string(
                    "table<identifier: string, enabled: bool, status: string, description: string, since: string, issue: string>",
                )),
            },
            Example {
                description: "List the columns reported for each experimental option.",
                example: "debug experimental-options | columns | to nuon",
                result: Some(Value::test_string(
                    "[identifier, enabled, status, description, since, issue]",
                )),
            },
            Example {
                description: "Look at the identifier of the first experimental option.",
                example: "debug experimental-options | first | get identifier | describe",
                result: Some(Value::test_string("string")),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DebugExperimentalOptions)
    }
}
