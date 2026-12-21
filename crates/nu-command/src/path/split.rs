use super::PathSubcommandArguments;
use nu_engine::command_prelude::*;
use nu_protocol::engine::StateWorkingSet;
use std::path::{Component, Path};

struct Arguments;

impl PathSubcommandArguments for Arguments {}

#[derive(Clone)]
pub struct PathSplit;

impl Command for PathSplit {
    fn name(&self) -> &str {
        "path split"
    }

    fn signature(&self) -> Signature {
        Signature::build("path split")
            .input_output_types(vec![
                (Type::String, Type::List(Box::new(Type::String))),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::List(Box::new(Type::String)))),
                ),
            ])
            .category(Category::Path)
    }

    fn description(&self) -> &str {
        "Split a path into a list based on the system's path separator."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let args = Arguments;

        // This doesn't match explicit nulls
        if let PipelineData::Empty = input {
            return Err(ShellError::PipelineEmpty { dst_span: head });
        }
        input.map(
            move |value| super::operate(&split, &args, value, head),
            engine_state.signals(),
        )
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let args = Arguments;

        // This doesn't match explicit nulls
        if let PipelineData::Empty = input {
            return Err(ShellError::PipelineEmpty { dst_span: head });
        }
        input.map(
            move |value| super::operate(&split, &args, value, head),
            working_set.permanent().signals(),
        )
    }

    #[cfg(windows)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Split a drive-relative path into parts.",
                example: "'C:Desktop' | path split",
                result: Some(Value::test_list(vec![
                    Value::test_string("C:"),
                    Value::test_string("Desktop"),
                ])),
            },
            Example {
                description: "Split a path into parts.",
                example: r"'C:\Users\viking\spam.txt' | path split",
                result: Some(Value::list(
                    vec![
                        Value::test_string(r"C:\"),
                        Value::test_string("Users"),
                        Value::test_string("viking"),
                        Value::test_string("spam.txt"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Split paths in list into parts.",
                example: r"[ C:\Users\viking\spam.txt C:\Users\viking\eggs.txt ] | path split",
                result: Some(Value::list(
                    vec![
                        Value::test_list(vec![
                            Value::test_string(r"C:\"),
                            Value::test_string("Users"),
                            Value::test_string("viking"),
                            Value::test_string("spam.txt"),
                        ]),
                        Value::test_list(vec![
                            Value::test_string(r"C:\"),
                            Value::test_string("Users"),
                            Value::test_string("viking"),
                            Value::test_string("eggs.txt"),
                        ]),
                    ],
                    Span::test_data(),
                )),
            },
        ]
    }

    #[cfg(not(windows))]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Split a path into parts.",
                example: "'/home/viking/spam.txt' | path split",
                result: Some(Value::list(
                    vec![
                        Value::test_string("/"),
                        Value::test_string("home"),
                        Value::test_string("viking"),
                        Value::test_string("spam.txt"),
                    ],
                    Span::test_data(),
                )),
            },
            Example {
                description: "Split paths in list into parts.",
                example: "[ /home/viking/spam.txt /home/viking/eggs.txt ] | path split",
                result: Some(Value::list(
                    vec![
                        Value::test_list(vec![
                            Value::test_string("/"),
                            Value::test_string("home"),
                            Value::test_string("viking"),
                            Value::test_string("spam.txt"),
                        ]),
                        Value::test_list(vec![
                            Value::test_string("/"),
                            Value::test_string("home"),
                            Value::test_string("viking"),
                            Value::test_string("eggs.txt"),
                        ]),
                    ],
                    Span::test_data(),
                )),
            },
        ]
    }
}

fn split(path: &Path, span: Span, _: &Arguments) -> Value {
    let mut components = path.components().peekable();
    let mut parts = Vec::new();
    while let Some(component) = components.next() {
        let mut part = component.as_os_str().to_string_lossy().into_owned();
        // Only join a root to an immediately preceding prefix. This keeps
        // C:\ rooted, C: drive-relative, and a standalone root intact.
        if matches!(component, Component::Prefix(_))
            && let Some(root) = components.next_if_eq(&Component::RootDir)
        {
            part.push_str(&root.as_os_str().to_string_lossy());
        }
        parts.push(Value::string(part, span));
    }
    Value::list(parts, span)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(PathSplit)
    }

    #[cfg(windows)]
    #[test]
    fn windows_roots_and_prefixes() {
        for (path, expected) in [
            ("C:Desktop", vec!["C:", "Desktop"]),
            (r"C:\Users", vec![r"C:\", "Users"]),
            (r"\Users", vec![r"\", "Users"]),
            (
                r"\\server\share\some\path",
                vec![r"\\server\share\", "some", "path"],
            ),
        ] {
            assert_eq!(
                split(Path::new(path), Span::test_data(), &Arguments),
                Value::test_list(expected.into_iter().map(Value::test_string).collect()),
                "{path}"
            );
        }
    }
}
