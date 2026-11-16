use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrStructured;

impl Command for AttrStructured {
    fn name(&self) -> &str {
        "attr structured"
    }

    // The decode block is a `Block`, not a closure, so const eval can materialize it as a
    // capture-free closure (see `eval_const_call_arg`). Like a `def` body, it sees `$in`,
    // constants, `$env` and, when it runs, the `let` variables declared before the extern.
    // `parse_extern_inner` rejects `mut` variables, as a `def` body does.
    fn signature(&self) -> Signature {
        Signature::build("attr structured")
            .input_output_types(vec![(
                Type::Nothing,
                Type::Record(
                    vec![
                        ("args".into(), Type::list(Type::String)),
                        ("decode".into(), Type::Closure),
                        ("pipe_only".into(), Type::Bool),
                    ]
                    .into(),
                ),
            )])
            .allow_variants_without_examples(true)
            .required(
                "args",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Arguments that make the external command print structured output.",
            )
            .required(
                "decode",
                SyntaxShape::Block,
                "Turns that output, given as `$in`, into data.",
            )
            .switch(
                "pipe-only",
                "Only decode when nushell uses the output; at the terminal run as written, keeping the command's terminal, help and watch modes.",
                None,
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute for getting structured output from an external command."
    }

    fn extra_description(&self) -> &str {
        "When the output of the extern is used by nushell (piped into an internal command or \
collected into a variable) or is the result shown in the terminal (the last statement at the \
prompt or of a script), the arguments are added right after the command's name and the output \
is decoded with the block. When the output goes to `print`, a file, `ignore`, `save`, `tee`, \
`complete` or another external command (`run-external` included), the command runs as \
written. The same holds when the extern is the last command of a `do` block or a custom \
command. A statement whose result is discarded, one followed by `;` or a newline, a loop body \
or a hook, also runs as written, so the command prints its own text. With `--pipe-only`, \
output shown in the terminal is not decoded either, so only output nushell uses is. Calling \
the command with a caret, like `^git status`, always runs it as written.

Decoding at the terminal has costs. The arguments come before the user's own at the terminal \
too, so a call they don't fit is decoded as well and comes out mangled: `pip list --help` \
shows its usage text as a record, and a format flag the user passes, as in \
`kubectl get pods -o wide`, can override them and break the decode. The command's output is \
captured instead of going to the terminal, so a command that checks for one leaves out its \
colors, pager and progress output. A block that collects its input, like `from json`, shows \
nothing until the command exits, which holds back watch modes such as `kubectl get pods -w`. \
For one call, use a caret call, like `^pip list --help`. For a command whose terminal output \
should stay its own, define the extern with `--pipe-only`.

When the command exits with a non-zero code, the error is reported as for any external \
command, following `display_errors.exit_code`. The block's input fails before the block sees \
the output, so a block that reads it as text shows nothing from a failing command. For a \
command whose output is still useful when it exits non-zero, start the block with `complete`, \
which gives the `stdout` and `exit_code` without failing. The exit code is then up to the \
block, and isn't reported. Only stdout reaches the block: a command's stderr goes to the \
terminal.

`tee` passes the command's own output on to the commands after it. When an extern has more \
than one `@structured`, the last one is used.

Like a `def` body, the block can read `$in`, `$env`, constants and the `let` variables \
declared before the extern, but not `mut` variables."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args: Value = call.req(engine_state, stack, 0)?;
        let decode: Value = call.req(engine_state, stack, 1)?;
        let pipe_only = call.has_flag(engine_state, stack, "pipe-only")?;
        Ok(structured_record(args, decode, pipe_only, call.head).into_pipeline_data())
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args: Value = call.req_const(working_set, stack, 0)?;
        let decode: Value = call.req_const(working_set, stack, 1)?;
        let pipe_only = call.has_flag_const(working_set, stack, "pipe-only")?;
        Ok(structured_record(args, decode, pipe_only, call.head).into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Get the changed files from `git status --porcelain` as a table.",
                example: r#"@structured [--porcelain] { lines | parse --regex '^(?<status>..) (?<file>.+)$' }
    extern "git status" []
    git status | where status =~ M | get file"#,
                result: None,
            },
            Example {
                description: "Get the installed Python packages from `pip list --format=json` as a table.",
                example: r#"@structured [--format=json] { from json }
    extern "pip list" []
    pip list | where name starts-with num"#,
                result: None,
            },
            Example {
                description: "Get the outdated Homebrew formulae from `brew outdated --json=v2` as a table.",
                example: r#"@structured [--json=v2] { from json | get formulae }
    extern "brew outdated" []
    brew outdated | where pinned == false | get name"#,
                result: None,
            },
            Example {
                description: "Get pods from kubectl as a table when the output is piped into `where`.",
                example: r#"@structured [-o json] { from json | get items }
    extern "kubectl get" [resource: string, --namespace(-n): string]: nothing -> table
    kubectl get pods | where status.phase != Running"#,
                result: None,
            },
            Example {
                description: "Get the outdated npm packages, although `npm outdated` exits with 1 when there are any.",
                example: r#"@structured [--json] { complete | get stdout | from json }
    extern "npm outdated" []
    npm outdated | columns"#,
                result: None,
            },
            Example {
                description: "Show `pip list` as a table only when piped, keeping pip's own text, `--help` and colors in the terminal.",
                example: r#"@structured --pipe-only [--format=json] { from json }
    extern "pip list" []
    pip list"#,
                result: None,
            },
        ]
    }
}

/// The record an `@structured` attribute evaluates to, read back as `StructuredOutput`.
fn structured_record(args: Value, decode: Value, pipe_only: bool, span: Span) -> Value {
    Value::record(
        record! {
            "args" => args,
            "decode" => decode,
            "pipe_only" => Value::bool(pipe_only, span),
        },
        span,
    )
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(AttrStructured)
    }
}
