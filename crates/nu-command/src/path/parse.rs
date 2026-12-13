use super::PathSubcommandArguments;
use nu_engine::command_prelude::*;
use nu_protocol::engine::StateWorkingSet;
use std::path::Path;

struct Arguments {
    extension: Option<Spanned<String>>,
}

impl PathSubcommandArguments for Arguments {}

#[derive(Clone)]
pub struct PathParse;

impl Command for PathParse {
    fn name(&self) -> &str {
        "path parse"
    }

    fn signature(&self) -> Signature {
        Signature::build("path parse")
            .input_output_types(vec![
                (Type::String, Type::record()),
                (Type::List(Box::new(Type::String)), Type::table()),
            ])
            .named(
                "extension",
                SyntaxShape::String,
                "Manually supply the extension (without the dot).",
                Some('e'),
            )
            .category(Category::Path)
    }

    fn description(&self) -> &str {
        "Convert a path into structured data."
    }

    fn extra_description(&self) -> &str {
        "Each path is split into a table with 'parent', 'stem' and 'extension' fields.
On Windows, an extra 'prefix' column is added."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let args = Arguments {
            extension: call.get_flag(engine_state, stack, "extension")?,
        };

        // This doesn't match explicit nulls
        if let PipelineData::Empty = input {
            return Err(ShellError::PipelineEmpty { dst_span: head });
        }
        input.map(
            move |value| super::operate(&parse, &args, value, head),
            engine_state.signals(),
        )
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let args = Arguments {
            extension: call.get_flag_const(stack, "extension")?,
        };

        // This doesn't match explicit nulls
        if let PipelineData::Empty = input {
            return Err(ShellError::PipelineEmpty { dst_span: head });
        }
        input.map(
            move |value| super::operate(&parse, &args, value, head),
            working_set.permanent().signals(),
        )
    }

    #[cfg(windows)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Parse a single path.",
                example: r"'C:\Users\viking\spam.txt' | path parse",
                result: Some(Value::test_record(record! {
                        "prefix" =>    Value::test_string("C:"),
                        "parent" =>    Value::test_string(r"C:\Users\viking"),
                        "stem" =>      Value::test_string("spam"),
                        "extension" => Value::test_string("txt"),
                })),
            },
            Example {
                description: "Replace a compound extension.",
                example: r"'C:\Users\viking\spam.tar.gz' | path parse --extension tar.gz | upsert extension { 'txt' }",
                result: Some(Value::test_record(record! {
                        "prefix" =>    Value::test_string("C:"),
                        "parent" =>    Value::test_string(r"C:\Users\viking"),
                        "stem" =>      Value::test_string("spam"),
                        "extension" => Value::test_string("txt"),
                })),
            },
            Example {
                description: "Ignore the extension.",
                example: r"'C:\Users\viking.d' | path parse --extension ''",
                result: Some(Value::test_record(record! {
                        "prefix" =>    Value::test_string("C:"),
                        "parent" =>    Value::test_string(r"C:\Users"),
                        "stem" =>      Value::test_string("viking.d"),
                        "extension" => Value::test_string(""),
                })),
            },
            Example {
                description: "Parse all paths in a list.",
                example: r"[ C:\Users\viking.d C:\Users\spam.txt ] | path parse",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                            "prefix" =>    Value::test_string("C:"),
                            "parent" =>    Value::test_string(r"C:\Users"),
                            "stem" =>      Value::test_string("viking"),
                            "extension" => Value::test_string("d"),
                    }),
                    Value::test_record(record! {
                            "prefix" =>    Value::test_string("C:"),
                            "parent" =>    Value::test_string(r"C:\Users"),
                            "stem" =>      Value::test_string("spam"),
                            "extension" => Value::test_string("txt"),
                    }),
                ])),
            },
        ]
    }

    #[cfg(not(windows))]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Parse a path.",
                example: "'/home/viking/spam.txt' | path parse",
                result: Some(Value::test_record(record! {
                        "parent" =>    Value::test_string("/home/viking"),
                        "stem" =>      Value::test_string("spam"),
                        "extension" => Value::test_string("txt"),
                })),
            },
            Example {
                description: "Replace a compound extension.",
                example: "'/home/viking/spam.tar.gz' | path parse --extension tar.gz | upsert extension { 'txt' }",
                result: Some(Value::test_record(record! {
                        "parent" =>    Value::test_string("/home/viking"),
                        "stem" =>      Value::test_string("spam"),
                        "extension" => Value::test_string("txt"),
                })),
            },
            Example {
                description: "Ignore the extension.",
                example: "'/etc/conf.d' | path parse --extension ''",
                result: Some(Value::test_record(record! {
                        "parent" =>    Value::test_string("/etc"),
                        "stem" =>      Value::test_string("conf.d"),
                        "extension" => Value::test_string(""),
                })),
            },
            Example {
                description: "Parse all paths in a list.",
                example: "[ /home/viking.d /home/spam.txt ] | path parse",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "parent" =>    Value::test_string("/home"),
                        "stem" =>      Value::test_string("viking"),
                        "extension" => Value::test_string("d"),
                    }),
                    Value::test_record(record! {
                        "parent" =>    Value::test_string("/home"),
                        "stem" =>      Value::test_string("spam"),
                        "extension" => Value::test_string("txt"),
                    }),
                ])),
            },
        ]
    }
}

fn parse(path: &Path, span: Span, args: &Arguments) -> Value {
    let mut record = Record::new();

    #[cfg(windows)]
    {
        use std::path::Component;

        let prefix = match path.components().next() {
            Some(Component::Prefix(prefix_component)) => {
                prefix_component.as_os_str().to_string_lossy()
            }
            _ => "".into(),
        };
        record.push("prefix", Value::string(prefix, span));
    }

    let parent = path
        .parent()
        .unwrap_or_else(|| "".as_ref())
        .to_string_lossy();

    record.push("parent", Value::string(parent, span));

    let basename = path
        .file_name()
        .unwrap_or_else(|| "".as_ref())
        .to_string_lossy();

    match &args.extension {
        Some(Spanned {
            item: extension,
            span: extension_span,
        }) => {
            let ext_with_dot = [".", extension].concat();
            if let Some(stem) = basename
                .strip_suffix(&ext_with_dot)
                .filter(|_| !extension.is_empty())
            {
                record.push("stem", Value::string(stem, span));
                record.push("extension", Value::string(extension, *extension_span));
            } else {
                record.push("stem", Value::string(basename, span));
                record.push("extension", Value::string("", span));
            }
        }
        None => {
            let extension = path.extension().unwrap_or_default().to_string_lossy();
            // `path join` only adds a dot for a non-empty extension. Keep any
            // trailing dot in the stem so joining the record preserves the name.
            let stem = if extension.is_empty() {
                basename
            } else {
                path.file_stem().unwrap_or_default().to_string_lossy()
            };

            record.push("stem", Value::string(stem, span));
            record.push("extension", Value::string(extension, span));
        }
    }

    Value::record(record, span)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(PathParse)
    }
}
