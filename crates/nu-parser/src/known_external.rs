use crate::{parse_calls::asks_for_help, parse_sequence::project_elements_with_working_set};
use nu_engine::{ClosureEvalOnce, command_prelude::*};
use nu_protocol::{
    CustomExample, DeclId, ExternDecl, Flag, OutDest, SyntaxShape,
    engine::{self, Closure, CommandType, Redirection, StateWorkingSet},
    ir::{self, DataSlice},
    shell_error::eval_block_with_input::EvalBlockWithInputError,
};

use std::{any::Any, sync::Arc};

#[derive(Clone)]
pub struct KnownExternal {
    pub decl: Arc<ExternDecl>,
    /// Classic Nushell [`Signature`] projected at declaration time (expanding `...type` spreads)
    /// for `help`, `scope commands`, and signature-based callers. It also holds the search terms
    /// and category its attributes give.
    pub projected_signature: Signature,
    pub attributes: Vec<(String, Value)>,
    pub examples: Vec<CustomExample>,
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

impl KnownExternal {
    /// The known external `decl_id` names, if it names one.
    pub(crate) fn find<'a>(
        working_set: &'a StateWorkingSet,
        decl_id: DeclId,
    ) -> Option<&'a KnownExternal> {
        (working_set.get_decl(decl_id) as &dyn Any).downcast_ref()
    }

    /// Project the signature again, after a change to the declaration or to a type it spreads.
    pub(crate) fn project(&mut self, working_set: &StateWorkingSet) {
        let projected = &mut self.projected_signature;
        let mut signature = Signature::new(std::mem::take(&mut projected.name));
        signature.search_terms = std::mem::take(&mut projected.search_terms);
        signature.category = projected.category.clone();
        *projected = project_extern_signature(working_set, &self.decl, signature);
    }
}

impl Command for KnownExternal {
    fn name(&self) -> &str {
        &self.decl.name
    }

    fn as_extern(&self) -> Option<&Arc<ExternDecl>> {
        Some(&self.decl)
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
        (self.projected_signature.search_terms.iter())
            .map(String::as_str)
            .collect()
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

        // `--help` asks for the program's own help, which is text to show, not data to decode. The
        // parser reads it as a word; a caller that names flags (`call_decl`) passes a flag.
        let asks_for_help = call.has_flag(engine_state, stack, "help")?
            || words(call, stack)
                .any(|word| asks_for_help(word.as_bytes(), &self.projected_signature));
        let structured = self
            .structured
            .as_ref()
            .filter(|structured| !asks_for_help && structured.applies_to(stack));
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
            let extern_call =
                ir_call_to_extern_call(stack, call, &extern_name, &self.projected_signature)?;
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

/// Project a classic Nushell [`Signature`] from an [`ExternDecl`] onto `signature`, which has
/// the name, search terms and category it keeps, using `working_set` to expand `...type` spreads
/// and resolve `TypeAlias` shapes for `help` and `scope commands`.
///
/// An extern takes words it doesn't declare, which `...args` stands for, unless it is strict.
pub(crate) fn project_extern_signature(
    working_set: &StateWorkingSet,
    decl: &ExternDecl,
    signature: Signature,
) -> Signature {
    let signature = project_declared_signature(working_set, decl, signature);
    if signature.rest_positional.is_some() || decl.is_strict() {
        return signature;
    }
    signature.rest(
        "args",
        SyntaxShape::ExternalArgument,
        "All other arguments to the command.",
    )
}

/// [`project_extern_signature`], with only the positionals the declaration names.
pub(crate) fn project_declared_signature(
    working_set: &StateWorkingSet,
    decl: &ExternDecl,
    mut signature: Signature,
) -> Signature {
    signature.description = decl.description().to_owned();
    signature.extra_description = decl.extra_description().to_owned();
    signature.allows_unknown_args = true;
    signature.rejects_unknown_flags = decl.is_strict();
    signature.input_output_types = decl.input_output_types.clone();

    if let Some(reading) = decl.readings.last() {
        project_elements_with_working_set(working_set, &reading.elements, &mut signature);
    }
    // A completer one reading names (`@complete`) completes the command, whichever reading it is.
    signature.complete = decl
        .readings
        .iter()
        .rev()
        .find_map(|reading| reading.complete);

    // Every extern keeps its projection, and the flags it gathers one by one leave room to spare.
    signature.named.shrink_to_fit();

    signature
}

/// The words of `call` before any `--`, as the parser reads a known extern's arguments.
fn words<'a>(call: &ir::Call, stack: &'a Stack) -> impl Iterator<Item = &'a str> {
    (call.arguments(stack).iter())
        .filter_map(|argument| match argument {
            engine::Argument::Positional {
                val: Value::String { val, .. } | Value::Glob { val, .. },
                ..
            } => Some(val.as_str()),
            _ => None,
        })
        .take_while(|word| *word != "--")
}

/// `word` with `~` and `...` expanded after its `=`, where it is `--name=value` (or `-n=value`)
/// and `signature` gives the flag a glob or a path, as they are in a value written apart from
/// it: `run-external` expands them only at the start of a word.
fn expand_attached(word: &str, signature: &Signature) -> Option<String> {
    let (flag, value) = word.split_once('=')?;
    let declared = match flag.strip_prefix("--") {
        Some(long) => signature.get_long_flag(long),
        None => {
            let mut short = flag.strip_prefix('-')?.chars();
            match (short.next(), short.next()) {
                (Some(short), None) => signature.get_short_flag(short),
                _ => None,
            }
        }
    }?;
    let takes_path = matches!(
        declared.arg.as_ref().map(SyntaxShape::strip_completion),
        Some(SyntaxShape::GlobPattern | SyntaxShape::Filepath | SyntaxShape::Directory)
    );
    takes_path.then(|| {
        let value = nu_path::dots::expand_ndots_safe(nu_path::expand_tilde(value));
        format!("{flag}={}", value.to_string_lossy())
    })
}

/// Transform the args from an `ir::Call` onto a `run-external` call
fn ir_call_to_extern_call(
    stack: &mut Stack,
    call: &ir::Call,
    extern_name: &[&str],
    signature: &Signature,
) -> Result<ir::Call, ShellError> {
    let mut extern_call = ir::Call::build(call.decl_id, call.head);

    // Add the command and subcommands
    for name in extern_name {
        extern_call.add_positional(stack, call.head, Value::string(*name, call.head));
    }

    // Add the arguments, reformatting named arguments into string positionals. The parser reads
    // a call's flags as words, but a plugin that calls the extern (`call_decl`) names them.
    for index in 0..call.args_len {
        match &call.arguments(stack)[index] {
            engine::Argument::Flag {
                data,
                name,
                short,
                span,
            } => {
                let option = Value::string(option_name(data, *name, *short), *span);
                extern_call.add_positional(stack, *span, option);
            }
            engine::Argument::Named {
                data,
                name,
                short,
                span,
                val,
                attached,
            } => {
                let flag = option_name(data, *name, *short);
                // Preserve `--flag=value` as a single argument instead of splitting it into
                // `--flag` and `value`.
                if *attached {
                    let combined = match val {
                        // `run-external` expands `~` only at the start of a word, so expand the
                        // value before the `--flag=` prefix goes on.
                        Value::Glob {
                            val,
                            no_expand: false,
                            ..
                        } => {
                            let val = nu_path::dots::expand_ndots_safe(nu_path::expand_tilde(val));
                            Value::string(format!("{flag}={}", val.to_string_lossy()), *span)
                        }
                        val => Value::string(format!("{flag}={}", val.coerce_string()?), *span),
                    };
                    extern_call.add_positional(stack, *span, combined);
                } else {
                    let (span, val) = (*span, val.clone());
                    extern_call.add_positional(stack, span, Value::string(flag, span));
                    extern_call.add_positional(stack, span, val);
                }
            }
            engine::Argument::Positional {
                span,
                val:
                    Value::Glob {
                        val,
                        no_expand: false,
                        ..
                    },
            } if let Some(word) = expand_attached(val, signature) => {
                let span = *span;
                extern_call.add_positional(stack, span, Value::string(word, span));
            }
            a @ (engine::Argument::Positional { .. }
            | engine::Argument::Spread { .. }
            | engine::Argument::ParserInfo { .. }) => {
                let argument = a.clone();
                extern_call.add_argument(stack, argument);
            }
        }
    }

    Ok(extern_call.finish())
}

/// The word an argument's flag is written as: `--name`, or `-n` for one with only a short form.
fn option_name(data: &[u8], name: DataSlice, short: DataSlice) -> String {
    match &data[name] {
        [] => format!("-{}", String::from_utf8_lossy(&data[short])),
        name => format!("--{}", String::from_utf8_lossy(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a caller that names the flags, a plugin's `call_decl`, passes on.
    #[test]
    fn named_flags_are_passed_as_words() {
        let mut stack = Stack::new();
        let span = Span::test_data();
        let word = |word: &str| Value::test_string(word);
        let call = ir::Call::build(DeclId::new(0), span)
            .add_flag(&mut stack, "force", "f", span)
            .add_named(&mut stack, "msg", "", span, word("hi"))
            .add_flag(&mut stack, "", "v", span)
            .add_positional(&mut stack, span, word("push"))
            .add_spread(&mut stack, span, Value::test_list(vec![word("a")]))
            .finish();
        let signature = Signature::new("git x");
        let call =
            ir_call_to_extern_call(&mut stack, &call, &["git", "x"], &signature).expect("a call");
        let words = call.rest_iter_flattened(&stack, 0).expect("words");
        assert_eq!(
            words,
            ["git", "x", "--force", "--msg", "hi", "-v", "push", "a"].map(word)
        );
    }
}
