use crate::filters::find_internal;
use nu_engine::{command_prelude::*, get_full_help, scope::ScopeData};
use nu_protocol::Effect;

#[derive(Clone)]
pub struct HelpExterns;

impl Command for HelpExterns {
    fn name(&self) -> &str {
        "help externs"
    }

    fn description(&self) -> &str {
        "Show help on nushell externs."
    }

    fn signature(&self) -> Signature {
        Signature::build("help externs")
            .effect(Effect::Reads)
            .category(Category::Core)
            .param(Parameter::Rest(
                PositionalArg::new("rest", SyntaxShape::String)
                    .desc("The name of extern to get help on.")
                    .completion(Completion::Builtin(BuiltinCompletion::Command {
                        internal_only: true,
                    })),
            ))
            .named(
                "find",
                SyntaxShape::String,
                "String to find in extern names and descriptions.",
                Some('f'),
            )
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .allow_variants_without_examples(true)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Look up the name of an extern defined in this scope.",
                example: "extern myapp []; help externs | where name == myapp | get name.0",
                result: Some(Value::test_string("myapp")),
            },
            Example {
                description: "Show the help page of one extern.",
                example: "extern myapp []; help externs myapp | lines | first",
                result: Some(Value::test_string("Usage:")),
            },
            Example {
                description: "Search extern names and descriptions for a string.",
                example: "extern myapp []; help externs --find myapp",
                result: None,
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
        help_externs(engine_state, stack, call)
    }
}

pub fn help_externs(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let head = call.head;
    let find: Option<Spanned<String>> = call.get_flag(engine_state, stack, "find")?;
    let rest: Vec<Spanned<String>> = call.rest(engine_state, stack, 0)?;

    if let Some(f) = find {
        let all_cmds_vec = build_help_externs(engine_state, stack, head);
        return find_internal(
            all_cmds_vec,
            engine_state,
            stack,
            &f.item,
            &["name", "description"],
            true,
            head,
        );
    }

    if rest.is_empty() {
        Ok(build_help_externs(engine_state, stack, head))
    } else {
        let mut name = String::new();

        for r in &rest {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(&r.item);
        }

        if let Some(decl) = engine_state.find_decl(name.as_bytes(), &[]) {
            let cmd = engine_state.get_decl(decl);
            let help_text = get_full_help(cmd, engine_state, stack, call.head);
            Ok(Value::string(help_text, call.head).into_pipeline_data())
        } else {
            Err(ShellError::CommandNotFound {
                span: Span::merge_many(rest.iter().map(|s| s.span)),
            })
        }
    }
}

fn build_help_externs(engine_state: &EngineState, stack: &Stack, span: Span) -> PipelineData {
    let mut scope = ScopeData::new(engine_state, stack);
    scope.populate_decls();
    Value::list(scope.collect_externs(span), span).into_pipeline_data()
}

#[cfg(test)]
mod test {
    #[test]
    fn test_examples() -> nu_test_support::Result {
        use super::HelpExterns;
        nu_test_support::test().examples(HelpExterns)
    }
}
