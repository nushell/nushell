use super::{sysinfo_error, trim_cstyle_null};
use nu_engine::command_prelude::*;
use nu_protocol::Effect;
use sysinfo::Users;

#[derive(Clone)]
pub struct SysUsers;

impl Command for SysUsers {
    fn name(&self) -> &str {
        "sys users"
    }

    fn signature(&self) -> Signature {
        Signature::build("sys users")
            .effect(Effect::Reads)
            .category(Category::System)
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    [
                        // Windows identifies a user by a string.
                        (
                            "id",
                            if cfg!(windows) {
                                Type::String
                            } else {
                                Type::Int
                            },
                        ),
                        ("name", Type::String),
                        ("groups", Type::list(Type::String)),
                    ]
                    .into(),
                ),
            )])
    }

    fn description(&self) -> &str {
        "View information about the users on the system."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(users(call.head)?.into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show info about the system users",
                example: "sys users",
                result: None,
            },
            Example {
                description: "Show the name and groups of each user",
                example: "sys users | select name groups",
                result: None,
            },
            Example {
                description: "Count the users known to the system",
                example: "sys users | length",
                result: None,
            },
        ]
    }
}

fn users(span: Span) -> Result<Value, ShellError> {
    let users = Users::new_with_refreshed_list()
        .map_err(|err| sysinfo_error(err, span))?
        .iter()
        .map(|user| {
            let groups = user
                .groups()
                .iter()
                .map(|group| Value::string(trim_cstyle_null(group.name()), span))
                .collect();

            // On Windows, Uid wraps a SID (Security Identifier) which is a string like "S-1-5-18"
            // On Unix-like systems (macOS, Linux, BSD), Uid wraps a numeric u32 user ID
            // We need conditional compilation to handle these platform differences
            #[cfg(windows)]
            let id_value = Value::string(user.id().to_string(), span);
            #[cfg(not(windows))]
            let id_value = {
                let id_ref: &u32 = user.id();
                Value::int((*id_ref) as i64, span)
            };

            let record = record! {
                "id" => id_value,
                "name" => Value::string(trim_cstyle_null(user.name()), span),
                "groups" => Value::list(groups, span),
            };

            Value::record(record, span)
        })
        .collect();

    Ok(Value::list(users, span))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SysUsers)
    }
}
