use crate::parse_sequence::project_elements_with_working_set;
use nu_engine::{ClosureEvalOnce, command_prelude::*};
use nu_protocol::{
    Category, CustomExample, ExternDecl, Flag, OutDest, SyntaxShape,
    engine::{self, Closure, CommandType, Redirection, StateWorkingSet},
    ir,
    shell_error::eval_block_with_input::EvalBlockWithInputError,
};

use std::sync::Arc;

#[derive(Clone)]
pub struct KnownExternal {
    pub decl: Arc<ExternDecl>,
    /// Classic Nushell [`Signature`] projected at declaration time (expanding `...type` spreads)
    /// for `help`, `scope commands`, and signature-based callers.
    pub projected_signature: Signature,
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
        self.projected_signature.clone()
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
        let decl_id = match engine_state.find_decl(b"run-external", &[]) {
            Some(decl_id) if engine_state.get_decl(decl_id).is_known_external() => {
                nu_engine::find_builtin_decl(engine_state, "run-external")
            }
            found => found,
        }
        .ok_or(ShellError::ExternalNotSupported { span: head_span })?;

        let command = engine_state.get_decl(decl_id);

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
        if let Some(structured) = structured {
            extern_name.extend(structured.args.iter().map(String::as_str));
        }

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
    fn examples_about(&self) -> Vec<Vec<String>> {
        (self.examples.iter())
            .map(|example| example.about.clone().unwrap_or_default())
            .collect()
    }
}

/// Append `named` to `signature.named`, deduplicating by long and short flag spellings so
/// diamond `...type` spreads and multi-branch groups never emit duplicate flags in `help` or
/// `scope commands`.
pub(crate) fn push_unique_projected_flag(signature: &mut Signature, mut named: Flag) {
    if !named.long.is_empty()
        && let Some(pos) = signature.named.iter().position(|f| f.long == named.long)
    {
        let free_short = named.short.filter(|&sh| {
            signature.named[pos].short.is_none()
                && !signature.named.iter().any(|f| f.short == Some(sh))
        });
        let existing = &mut signature.named[pos];
        if existing.desc.is_empty() && !named.desc.is_empty() {
            existing.desc = named.desc;
        }
        if existing.arg.is_none() && named.arg.is_some() {
            existing.arg = named.arg;
            existing.completion = named.completion;
        }
        if let Some(sh) = free_short {
            existing.short = Some(sh);
        }
        return;
    }
    if let Some(sh) = named.short
        && signature.named.iter().any(|f| f.short == Some(sh))
    {
        if named.long.is_empty() {
            return;
        }
        named.short = None;
    }
    if !named.long.is_empty() || named.short.is_some() {
        signature.named.push(named);
    }
}

/// Project a classic Nushell [`Signature`] from an [`ExternDecl`] using `working_set` to expand
/// `...type` spreads and resolve `TypeAlias` shapes for `help` and `scope commands`.
pub(crate) fn project_extern_signature(
    working_set: &StateWorkingSet,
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
        project_elements_with_working_set(working_set, &reading.elements, &mut signature);
    }
    // A completer one reading names (`@complete`) completes the command, whichever reading it is.
    signature.complete = decl
        .readings
        .iter()
        .rev()
        .find_map(|reading| reading.complete);

    if signature.rest_positional.is_none() {
        signature = signature.rest(
            "args",
            SyntaxShape::ExternalArgument,
            "All other arguments to the command.",
        );
    }
    // Every extern keeps its projection, and the flags it gathers one by one leave room to spare.
    signature.named.shrink_to_fit();

    signature
}

/// Transform the args from an `ir::Call` onto a `run-external` call
fn ir_call_to_extern_call(
    stack: &mut Stack,
    call: &ir::Call,
    extern_name: &[&str],
) -> Result<ir::Call, ShellError> {
    let mut extern_call = ir::Call::build(call.decl_id, call.head);

    for name in extern_name {
        extern_call.add_positional(stack, call.head, Value::string(*name, call.head));
    }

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
