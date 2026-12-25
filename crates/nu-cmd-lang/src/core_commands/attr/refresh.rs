use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrRefresh;

impl Command for AttrRefresh {
    fn name(&self) -> &str {
        "attr refresh"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr refresh")
            .input_output_type(
                Type::Nothing,
                // `watch` is `nothing` where no files are named.
                Type::Record(
                    [
                        ("when", Type::Any),
                        (
                            "watch",
                            Type::one_of([Type::list(Type::String), Type::Nothing]),
                        ),
                    ]
                    .into(),
                ),
            )
            .optional(
                "when",
                SyntaxShape::OneOf(vec![SyntaxShape::Duration, SyntaxShape::String]),
                "`once` (once a session), `live` (never cached) or how long the rows stay fresh.",
            )
            .named(
                "watch",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Files whose change makes the rows stale, relative to the working directory.",
                None,
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute saying when the rows a completion provider returns go stale."
    }

    fn extra_description(&self) -> &str {
        "A provider is a `def` whose rows an `extern` offers with `@provider.column`. Completion \
keeps its rows, keyed by the values bound to its parameters and the working directory, and \
refreshes them as the attribute says: `@refresh once` once a session, `@refresh live` on every \
use, `@refresh 30sec` when they are older than that (the stale rows show while new ones are \
fetched), `@refresh --watch [.git/HEAD]` when one of the files changes. A duration and \
`--watch` combine. Without the attribute, files the provider reads with `open`, `ls` or `glob` \
are watched, and a provider that runs an external command is refreshed after two seconds."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let when: Option<Value> = call.opt(engine_state, stack, 0)?;
        let watch: Option<Value> = call.get_flag(engine_state, stack, "watch")?;
        Ok(policy(when, watch, call.head).into_pipeline_data())
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let when: Option<Value> = call.opt_const(stack, 0)?;
        let watch: Option<Value> = call.get_flag_const(stack, "watch")?;
        Ok(policy(when, watch, call.head).into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Refresh git refs when the repository's refs change.",
                example: "@refresh --watch [.git/HEAD .git/refs .git/packed-refs]
    def git-refs []: nothing -> table<name: string> { ^git for-each-ref --format '%(refname:short)' | lines | wrap name }",
                result: None,
            },
            Example {
                description: "Never cache a process list.",
                example: "@refresh live
    def procs [] { ps | select pid name }",
                result: None,
            },
        ]
    }
}

fn policy(when: Option<Value>, watch: Option<Value>, span: Span) -> Value {
    Value::record(
        record! {
            "when" => when.unwrap_or(Value::nothing(span)),
            "watch" => watch.unwrap_or(Value::nothing(span)),
        },
        span,
    )
}
