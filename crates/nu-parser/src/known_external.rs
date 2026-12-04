use crate::parse_sequence::project_elements;
use nu_engine::{ClosureEvalOnce, command_prelude::*};
use nu_protocol::{
    Category, CustomExample, ExternDecl, OutDest, SyntaxShape,
    engine::{self, Closure, CommandType, Redirection},
    ir,
    shell_error::eval_block_with_input::EvalBlockWithInputError,
};

use std::sync::Arc;

#[derive(Clone)]
pub struct KnownExternal {
    pub decl: Arc<ExternDecl>,
    pub attributes: Vec<(String, Value)>,
    pub examples: Vec<CustomExample>,
    pub search_terms: Vec<String>,
    pub category: Category,
    /// How to get data from the command, from its `@structured` attribute.
    pub structured: Option<StructuredOutput>,
    /// The span of the `extern` declaration, used to look up its source file.
    pub span: Span,
}

/// The `@structured` attribute of an extern (the record `attr structured` returns).
#[derive(Clone, nu_protocol::FromValue)]
pub struct StructuredOutput {
    /// Arguments that make the command print structured output. They go right after the
    /// command's name words, so a `--` the user passes still comes after them.
    pub args: Vec<String>,
    /// Turns the command's output into data.
    pub decode: Closure,
    /// Only decode when nushell uses the output, and run as written when it goes to the
    /// terminal (the `--pipe-only` flag of `attr structured`).
    pub pipe_only: bool,
}

impl StructuredOutput {
    /// Whether the output of this call should be decoded.
    ///
    /// That is the case when stdout is piped into an internal command, collected into a value,
    /// or, unless `pipe_only` is set, is the result shown in the terminal ([`OutDest::Print`]:
    /// the last statement at the prompt or of a script, also through a `do` block or custom
    /// command). A statement whose result is discarded (followed by `;` or a newline, a loop
    /// body, a hook) gets [`OutDest::Inherit`] and runs as written, so the command prints its
    /// own text. Output that goes to a file is left alone, as is output piped into a command
    /// that reads it as text (an external command, `run-external` and `print` ask for
    /// [`OutDest::PipeRaw`]), into a byte sink (`save`, `tee`, `complete` and `ignore` ask for
    /// [`OutDest::PipeSeparate`]), or merged with stderr (`o+e>|`).
    fn applies_to(&self, stack: &Stack) -> bool {
        let stdout_applies = match stack.stdout() {
            OutDest::Pipe | OutDest::Value => true,
            OutDest::Print => !self.pipe_only,
            _ => false,
        };
        stdout_applies && !matches!(stack.stderr(), OutDest::Pipe)
    }
}

impl Command for KnownExternal {
    fn name(&self) -> &str {
        &self.decl.name
    }

    fn as_extern(&self) -> Option<&ExternDecl> {
        Some(&self.decl)
    }

    fn as_extern_arc(&self) -> Option<Arc<ExternDecl>> {
        Some(Arc::clone(&self.decl))
    }

    fn signature(&self) -> Signature {
        project_extern_signature(&self.decl, &self.search_terms, self.category.clone())
    }

    fn description(&self) -> &str {
        self.decl.description()
    }

    fn extra_description(&self) -> &str {
        self.decl.extra_description()
    }

    fn search_terms(&self) -> Vec<&str> {
        self.search_terms.iter().map(String::as_str).collect()
    }

    fn command_type(&self) -> CommandType {
        CommandType::External
    }

    fn decl_span(&self) -> Option<Span> {
        Some(self.span)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head_span = call.head;
        // An extern named `run-external` is this function, so don't call it (#11335).
        // The built-in fallback ignores `hide`. A hidden `run-external` with no extern
        // is still an error. A custom `run-external` is not run here (`Command::run`
        // errors on it); `^cmd` goes through the compiler.
        let decl_id = match engine_state.find_decl(b"run-external", &[]) {
            Some(decl_id) if engine_state.get_decl(decl_id).is_known_external() => {
                nu_engine::find_builtin_decl(engine_state, "run-external")
            }
            found => found,
        }
        .ok_or(ShellError::ExternalNotSupported { span: head_span })?;

        let command = engine_state.get_decl(decl_id);

        // Prefer reverse lookup so module imports keep a qualified name (e.g. `cargo add`).
        // When an `alias` shadows the extern's name, lookup fails — fall back to the name
        let extern_name_str =
            if let Some(name_bytes) = engine_state.find_decl_name(call.decl_id, &[]) {
                String::from_utf8_lossy(name_bytes).into_owned()
            } else {
                self.name().to_string()
            };

        let mut extern_name: Vec<_> = extern_name_str.split_whitespace().collect();

        if extern_name.is_empty() {
            return Err(ShellError::NushellFailedSpanned {
                msg: "known external name not found".to_string(),
                label: "could not find name for this command".to_string(),
                span: call.head,
            });
        }

        let structured = self
            .structured
            .as_ref()
            .filter(|structured| structured.applies_to(stack));
        // The structured-output arguments follow the name words, before the user's arguments.
        if let Some(structured) = structured {
            extern_name.extend(structured.args.iter().map(String::as_str));
        }

        // Output shown in the terminal is captured so the decode block can read it.
        let capture_stdout = structured.is_some() && matches!(stack.stdout(), OutDest::Print);
        let output = {
            let mut guard;
            let stack: &mut Stack = if capture_stdout {
                guard = stack.push_redirection(Some(Redirection::Pipe(OutDest::Pipe)), None);
                &mut guard
            } else {
                stack
            };
            let extern_call = ir_call_to_extern_call(stack, call, &extern_name)?;
            command.run(engine_state, stack, &extern_call, input)
        }?;

        match structured {
            // Errors from the decode block also point at the call that ran it. Exit-status
            // errors stay bare, so `display_errors` applies to them as to any external.
            Some(structured) => {
                ClosureEvalOnce::try_new(engine_state, stack, structured.decode.clone(), head_span)?
                    .run_with_input(output)
                    .map_err(|err| match err {
                        ShellError::NonZeroExitCode { .. } => err,
                        err => EvalBlockWithInputError::wrap(
                            err,
                            head_span,
                            EvalBlockWithInputError::CALLER,
                        ),
                    })
            }
            None => Ok(output),
        }
    }

    // An extern reads its input as text, like `^cmd`.
    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeRaw), None)
    }

    fn attributes(&self) -> Vec<(String, Value)> {
        self.attributes.clone()
    }

    fn examples(&self) -> Vec<Example<'_>> {
        self.examples
            .iter()
            .map(CustomExample::to_example)
            .collect()
    }
}

/// Project a classic Nushell [`Signature`] lazily from an [`ExternDecl`] for `help`,
/// `scope commands`, and signature-based callers.
pub(crate) fn project_extern_signature(
    decl: &ExternDecl,
    search_terms: &[String],
    category: Category,
) -> Signature {
    let mut signature = Signature::new(decl.name.clone());
    signature.description = decl.description().to_owned();
    signature.extra_description = decl.extra_description().to_owned();
    signature.search_terms = search_terms.to_vec();
    signature.category = category;
    signature.allows_unknown_args = true;
    signature.input_output_types = decl.input_output_types.clone();

    if let Some(reading) = decl.readings.last() {
        signature.rejects_unknown_flags = reading.strict;
        signature.complete = reading.complete;
        project_elements(&reading.elements, &mut signature, |shape| {
            (
                standalone_word_shape(shape),
                shape.completion().map(|c| c.item.clone()),
            )
        });
    }

    if signature.rest_positional.is_none() {
        signature = signature.rest(
            "args",
            SyntaxShape::ExternalArgument,
            "All other arguments to the command.",
        );
    }

    signature
}

/// Normalize a completion-language [`SyntaxShape`] for an extern word without a working set.
fn standalone_word_shape(shape: &SyntaxShape) -> SyntaxShape {
    match shape.strip_completion() {
        SyntaxShape::Sequence(_)
        | SyntaxShape::TypeRef(_)
        | SyntaxShape::SequenceBuiltin(_)
        | SyntaxShape::ExternArgv(_) => SyntaxShape::String,
        SyntaxShape::List(_) | SyntaxShape::Record(_) | SyntaxShape::Table(_) => {
            SyntaxShape::String
        }
        other => other.clone(),
    }
}

/// Transform the args from an `ir::Call` onto a `run-external` call
fn ir_call_to_extern_call(
    stack: &mut Stack,
    call: &ir::Call,
    extern_name: &[&str],
) -> Result<ir::Call, ShellError> {
    let mut extern_call = ir::Call::build(call.decl_id, call.head);

    // Add the command and subcommands
    for name in extern_name {
        extern_call.add_positional(stack, call.head, Value::string(*name, call.head));
    }

    // Known externals parse every argument verbatim as Unknown/Spread (like `^cmd`), so
    // `ir::Call` only carries positional/spread arguments to forward untouched.
    for index in 0..call.args_len {
        match &call.arguments(stack)[index] {
            a @ (engine::Argument::Positional { .. }
            | engine::Argument::Spread { .. }
            | engine::Argument::ParserInfo { .. }) => {
                extern_call.add_argument(stack, a.clone());
            }
            engine::Argument::Flag { .. } | engine::Argument::Named { .. } => {}
        }
    }

    Ok(extern_call.finish())
}
