use super::PathSubcommandArguments;
use nu_engine::command_prelude::*;
use nu_protocol::engine::StateWorkingSet;
use std::path::{Path, PathBuf};

struct Arguments {
    append: Vec<Spanned<String>>,
    separator: Option<String>,
}

impl PathSubcommandArguments for Arguments {}

#[derive(Clone)]
pub struct PathJoin;

impl Command for PathJoin {
    fn name(&self) -> &str {
        "path join"
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::Nothing
    }

    fn signature(&self) -> Signature {
        Signature::build("path join")
            .input_output_types(vec![
                (Type::String, Type::String),
                (Type::List(Box::new(Type::String)), Type::String),
                (Type::record(), Type::String),
                (Type::table(), Type::List(Box::new(Type::String))),
            ])
            .named(
                "separator",
                SyntaxShape::String,
                "Replace all platform path separators in the joined path with this string.",
                Some('s'),
            )
            .rest(
                "append",
                SyntaxShape::String,
                "Path to append to the input.",
            )
            .category(Category::Path)
    }

    fn description(&self) -> &str {
        "Join a structured path or a list of path parts."
    }

    fn extra_description(&self) -> &str {
        "Optionally, append an additional path to the result. It is designed to accept
the output of 'path parse' and 'path split' subcommands."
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
        let args = Arguments {
            append: call.rest(engine_state, stack, 0)?,
            separator: call.get_flag(engine_state, stack, "separator")?,
        };

        run(call, &args, input)
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args = Arguments {
            append: call.rest_const(stack, 0)?,
            separator: call.get_flag_const(stack, "separator")?,
        };

        run(call, &args, input)
    }

    #[cfg(windows)]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Append a filename to a path.",
                example: r"'C:\Users\viking' | path join spam.txt",
                result: Some(Value::test_string(r"C:\Users\viking\spam.txt")),
            },
            Example {
                description: "Append a filename to a path.",
                example: r"'C:\Users\viking' | path join spams this_spam.txt",
                result: Some(Value::test_string(r"C:\Users\viking\spams\this_spam.txt")),
            },
            Example {
                description: "Use relative paths, e.g. '..' will go up one directory.",
                example: r"'C:\Users\viking' | path join .. folder",
                result: Some(Value::test_string(r"C:\Users\viking\..\folder")),
            },
            Example {
                description: "Use absolute paths, e.g. '/' will bring you to the top level directory.",
                example: r"'C:\Users\viking' | path join / folder",
                result: Some(Value::test_string("C:/folder")),
            },
            Example {
                description: "Join a list of parts into a path.",
                example: r"[ 'C:' '\' 'Users' 'viking' 'spam.txt' ] | path join",
                result: Some(Value::test_string(r"C:\Users\viking\spam.txt")),
            },
            Example {
                description: "Join a Windows path using forward slashes.",
                example: r"'C:\Users\viking' | path split | path join --separator '/'",
                result: Some(Value::test_string("C:/Users/viking")),
            },
            Example {
                description: "Join a structured path into a path.",
                example: r"{ parent: 'C:\Users\viking', stem: 'spam', extension: 'txt' } | path join",
                result: Some(Value::test_string(r"C:\Users\viking\spam.txt")),
            },
            Example {
                description: "Join a table of structured paths into a list of paths.",
                example: r"[ [parent stem extension]; ['C:\Users\viking' 'spam' 'txt']] | path join",
                result: Some(Value::list(
                    vec![Value::test_string(r"C:\Users\viking\spam.txt")],
                    Span::test_data(),
                )),
            },
        ]
    }

    #[cfg(not(windows))]
    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Append a filename to a path.",
                example: "'/home/viking' | path join spam.txt",
                result: Some(Value::test_string("/home/viking/spam.txt")),
            },
            Example {
                description: "Append a filename to a path.",
                example: "'/home/viking' | path join spams this_spam.txt",
                result: Some(Value::test_string("/home/viking/spams/this_spam.txt")),
            },
            Example {
                description: "Use relative paths, e.g. '..' will go up one directory.",
                example: "'/home/viking' | path join .. folder",
                result: Some(Value::test_string("/home/viking/../folder")),
            },
            Example {
                description: "Use absolute paths, e.g. '/' will bring you to the top level directory.",
                example: "'/home/viking' | path join / folder",
                result: Some(Value::test_string("/folder")),
            },
            Example {
                description: "Join a list of parts into a path.",
                example: "[ '/' 'home' 'viking' 'spam.txt' ] | path join",
                result: Some(Value::test_string("/home/viking/spam.txt")),
            },
            Example {
                description: "Join path parts using backslashes.",
                example: r"[home viking spam.txt] | path join --separator '\'",
                result: Some(Value::test_string(r"home\viking\spam.txt")),
            },
            Example {
                description: "Join a structured path into a path.",
                example: "{ parent: '/home/viking', stem: 'spam', extension: 'txt' } | path join",
                result: Some(Value::test_string("/home/viking/spam.txt")),
            },
            Example {
                description: "Join a table of structured paths into a list of paths.",
                example: "[[ parent stem extension ]; [ '/home/viking' 'spam' 'txt' ]] | path join",
                result: Some(Value::list(
                    vec![Value::test_string("/home/viking/spam.txt")],
                    Span::test_data(),
                )),
            },
        ]
    }
}

fn run(call: &Call, args: &Arguments, input: PipelineData) -> Result<PipelineData, ShellError> {
    let head = call.head;

    match input {
        PipelineData::Value(val, md) => Ok(PipelineData::value(handle_value(val, args, head)?, md)),
        PipelineData::ListStream(stream, metadata) => Ok(PipelineData::value(
            handle_value(stream.into_value()?, args, head)?,
            metadata,
        )),
        PipelineData::ByteStream(stream, metadata) => Ok(PipelineData::value(
            handle_value(stream.into_value()?, args, head)?,
            metadata,
        )),
        PipelineData::Empty => Err(ShellError::PipelineEmpty { dst_span: head }),
    }
}

fn handle_value(v: Value, args: &Arguments, head: Span) -> Result<Value, ShellError> {
    let span = v.span();
    match v {
        Value::String { ref val, .. } => Ok(join_single(Path::new(val), head, args)),
        Value::Record { val, .. } => join_record(&val, head, span, args),
        Value::List { vals, .. } => join_list(&vals, head, span, args),

        _ => Err(super::err_from_value(&v, head)),
    }
}

fn join_single(path: &Path, head: Span, args: &Arguments) -> Value {
    let mut result = path.to_path_buf();
    for path_to_append in &args.append {
        result.push(&path_to_append.item)
    }

    let path = result.to_string_lossy();
    match &args.separator {
        Some(separator) => Value::string(path.replace(std::path::is_separator, separator), head),
        None => Value::string(path, head),
    }
}

fn join_list(
    parts: &[Value],
    head: Span,
    span: Span,
    args: &Arguments,
) -> Result<Value, ShellError> {
    let path: Result<PathBuf, ShellError> = parts.iter().map(Value::coerce_string).collect();

    if let Ok(path) = path {
        Ok(join_single(&path, head, args))
    } else {
        let vals = parts
            .iter()
            .map(|part| match part {
                Value::Record { val, .. } => join_record(val, head, span, args),
                _ => Err(ShellError::OnlySupportsThisInputType {
                    exp_input_type: "string or record".into(),
                    wrong_type: part.get_type().to_string(),
                    dst_span: head,
                    src_span: span,
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Value::list(vals, span))
    }
}

fn join_record(
    record: &Record,
    head: Span,
    span: Span,
    args: &Arguments,
) -> Result<Value, ShellError> {
    let path = merge_record(record, head, span)?;
    Ok(join_single(path.as_path(), head, args))
}

fn merge_record(record: &Record, head: Span, span: Span) -> Result<PathBuf, ShellError> {
    for key in record.columns() {
        if !super::ALLOWED_COLUMNS.contains(&key.as_str()) {
            let allowed_cols = super::ALLOWED_COLUMNS.join(", ");
            return Err(ShellError::UnsupportedInput {
                msg: format!(
                    "Column '{key}' is not valid for a structured path. Allowed columns on this platform are: {allowed_cols}"
                ),
                input: "value originates from here".into(),
                msg_span: head,
                input_span: span,
            });
        }
    }

    let mut result = PathBuf::new();

    #[cfg(windows)]
    if let Some(val) = record.get("prefix") {
        let p = val.coerce_str()?;
        if !p.is_empty() {
            result.push(p.as_ref());
        }
    }

    if let Some(val) = record.get("parent") {
        let p = val.coerce_str()?;
        if !p.is_empty() {
            result.push(p.as_ref());
        }
    }

    let mut basename = String::new();
    if let Some(val) = record.get("stem") {
        let p = val.coerce_str()?;
        if !p.is_empty() {
            basename.push_str(&p);
        }
    }

    if let Some(val) = record.get("extension") {
        let p = val.coerce_str()?;
        if !p.is_empty() {
            basename.push('.');
            basename.push_str(&p);
        }
    }

    if !basename.is_empty() {
        result.push(basename);
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(PathJoin)
    }
}
