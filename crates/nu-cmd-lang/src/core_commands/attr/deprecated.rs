use nu_cmd_base::WrapCall;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrDeprecated;

impl Command for AttrDeprecated {
    fn name(&self) -> &str {
        "attr deprecated"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr deprecated")
            .input_output_type(Type::Nothing, Type::record())
            .optional(
                "message",
                SyntaxShape::String,
                "Help message to include with deprecation warning.",
            )
            .named(
                "flag",
                SyntaxShape::String,
                "Mark a flag as deprecated by its long name, with or without --.",
                None,
            )
            .named(
                "since",
                SyntaxShape::String,
                "Denote a version when this item was deprecated.",
                Some('s'),
            )
            .named(
                "remove",
                SyntaxShape::String,
                "Denote a version when this item will be removed.",
                Some('r'),
            )
            .param(
                Flag::new("report")
                    .arg(SyntaxShape::String)
                    .desc("How to warn about this item. One of: first (default), every")
                    .completion(Completion::new_list(&["first", "every"])),
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute for marking a command or flag as deprecated."
    }

    fn extra_description(&self) -> &str {
        "\
            Mark a command (default) or flag/switch (--flag) as deprecated. \
            By default, only the first usage will trigger a deprecation warning.\n\
            \n\
            A help message can be included to provide more context for the deprecation, \
            such as what to use as a replacement.\n\
            \n\
            Also consider setting the category to deprecated with @category deprecated\
        "
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let call = WrapCall::Eval(engine_state, stack, call);
        Ok(deprecated_record(call)?.into_pipeline_data())
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let call = WrapCall::ConstEval(working_set, stack, call);
        Ok(deprecated_record(call)?.into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Add a deprecation warning to a custom command.",
                example: "@deprecated
    def outdated [] {}",
                result: Some(Value::nothing(Span::test_data())),
            },
            Example {
                description: "Add a deprecation warning with a custom message.",
                example: r###"@deprecated "Use my-new-command instead."
    @category deprecated
    def my-old-command [] {}"###,
                result: Some(Value::string(
                    "Use my-new-command instead.",
                    Span::test_data(),
                )),
            },
            Example {
                description: "Announce when a command was deprecated and when it is removed.",
                example: r#"@deprecated --since 0.100.0 --remove 0.110.0
    def old-cmd [] { "old" }
    old-cmd"#,
                result: Some(Value::test_string("old")),
            },
        ]
    }
}

fn deprecated_record(call: WrapCall) -> Result<Value, ShellError> {
    let (call, message): (_, Option<Spanned<String>>) = call.opt(0)?;
    let (call, flag): (_, Option<Spanned<String>>) = call.get_flag("flag")?;
    let (call, since): (_, Option<Spanned<String>>) = call.get_flag("since")?;
    let (call, remove): (_, Option<Spanned<String>>) = call.get_flag("remove")?;
    let (call, report): (_, Option<Spanned<String>>) = call.get_flag("report")?;

    let mut record = Record::new();
    if let Some(message) = message {
        record.push("help", Value::string(message.item, message.span))
    }
    if let Some(Spanned { item, span }) = flag {
        // deprecation_info skips malformed records, so report the error here.
        let name = item.strip_prefix("--").unwrap_or(&item);
        if name.is_empty() || name.starts_with('-') {
            return Err(ShellError::IncorrectValue {
                msg: "Give the flag's long name, like `foo` or `--foo`".into(),
                val_span: span,
                call_span: call.head(),
            });
        }
        record.push("flag", Value::string(name, span))
    }
    if let Some(since) = since {
        record.push("since", Value::string(since.item, since.span))
    }
    if let Some(remove) = remove {
        record.push("expected_removal", Value::string(remove.item, remove.span))
    }

    let report = if let Some(Spanned { item, span }) = report {
        match item.as_str() {
            "every" => Value::string(item, span),
            "first" => Value::string(item, span),
            _ => {
                return Err(ShellError::IncorrectValue {
                    msg: "The report mode must be one of: every, first".into(),
                    val_span: span,
                    call_span: call.head(),
                });
            }
        }
    } else {
        Value::string("first", call.head())
    };
    record.push("report", report);

    Ok(Value::record(record, call.head()))
}
