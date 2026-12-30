use crate::filters::find_internal;
use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::DeclId;
use std::collections::HashSet;

#[derive(Clone)]
pub struct HelpCommands;

impl Command for HelpCommands {
    fn name(&self) -> &str {
        "help commands"
    }

    fn description(&self) -> &str {
        "Show help on nushell commands."
    }

    fn signature(&self) -> Signature {
        Signature::build("help commands")
            .category(Category::Core)
            .param(Parameter::Rest(
                PositionalArg::new("rest", SyntaxShape::String)
                    .desc("The name of command to get help on.")
                    .completion(Completion::commands(CommandNames::Internal)),
            ))
            .named(
                "find",
                SyntaxShape::String,
                "String to find in command names, descriptions, and search terms.",
                Some('f'),
            )
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    [
                        ("name", Type::String),
                        ("category", Type::String),
                        ("command_type", Type::String),
                        ("description", Type::String),
                        (
                            "params",
                            Type::Table(
                                [
                                    ("name", Type::String),
                                    ("type", Type::String),
                                    ("required", Type::Bool),
                                    ("description", Type::String),
                                ]
                                .into(),
                            ),
                        ),
                        (
                            "input_output",
                            Type::Table([("input", Type::String), ("output", Type::String)].into()),
                        ),
                        ("search_terms", Type::String),
                        ("is_const", Type::Bool),
                    ]
                    .into(),
                ),
            )])
            .allow_variants_without_examples(true)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        help_commands(engine_state, stack, call)
    }
}

pub fn help_commands(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let head = call.head;
    let find: Option<Spanned<String>> = call.get_flag(engine_state, stack, "find")?;
    let rest: Vec<Spanned<String>> = call.rest(engine_state, stack, 0)?;

    if let Some(f) = find {
        let all_cmds_vec = build_help_commands(engine_state, head);
        return find_internal(
            all_cmds_vec,
            engine_state,
            stack,
            &f.item,
            &["name", "description", "search_terms"],
            true,
            head,
        );
    }

    if rest.is_empty() {
        Ok(build_help_commands(engine_state, head))
    } else {
        let mut name = String::new();

        for r in &rest {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(&r.item);
        }

        // Try to find the command, resolving aliases if necessary
        let decl_id = find_decl_with_alias_resolution(engine_state, name.as_bytes());

        if let Some(decl) = decl_id {
            let help_text = help_text_for_name(decl, &name, engine_state, stack, head);
            Ok(Value::string(help_text, call.head).into_pipeline_data())
        } else {
            Err(ShellError::CommandNotFound {
                span: Span::merge_many(rest.iter().map(|s| s.span)),
            })
        }
    }
}

/// The help text of a declaration, with the usage line showing how to call it by `name`.
///
/// A module's command is called by its module-qualified name (e.g. `clip prefix`), but its
/// signature only has the name it was defined with (`prefix`, or `main` for the module itself).
pub(super) fn help_text_for_name(
    decl_id: DeclId,
    name: &str,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> String {
    let cmd = engine_state.get_decl(decl_id);
    let sig = engine_state.get_signature(cmd);
    let help_text = get_full_help(cmd, engine_state, stack, head);

    if name == sig.name && !cmd.is_alias() {
        return help_text;
    }
    // Alias help includes the target's help. Match its keyword formatting and
    // omit any positional arguments the alias already supplies.
    let alias = cmd.as_alias();
    let target = alias
        .and_then(|alias| alias.command.as_deref())
        .unwrap_or(cmd);
    let sig = sig.for_help(target.command_type());
    let mut scoped = engine_state
        .get_signature_in_scope(name.to_owned(), decl_id)
        .for_help(target.command_type());
    // Counting arguments alone misses a skipped keyword in `try {} finally {}`.
    if let Some(alias) = alias
        && let nu_protocol::ast::Expr::Call(call) = &alias.wrapped_call.expr
        && let Some((keyword, _)) = call
            .positional_iter()
            .last()
            .and_then(|arg| arg.as_keyword_with_name())
        && let Some(index) = scoped
            .optional_positional
            .iter()
            .position(|arg| matches!(&arg.shape, SyntaxShape::Keyword(kw, _) if kw == keyword))
    {
        scoped.optional_positional.drain(..=index);
    }
    // Match the whole usage line with its indentation, so that a `> name` in the description
    // is left alone.
    let usage = |sig: Signature| format!(":\n  > {}\n", sig.call_signature());
    help_text.replacen(&usage(sig), &usage(scoped), 1)
}

fn find_decl_with_alias_resolution(engine_state: &EngineState, name: &[u8]) -> Option<DeclId> {
    let mut name = std::borrow::Cow::Borrowed(name);
    let mut visited = HashSet::new();

    loop {
        if let Some(decl_id) = engine_state.find_decl(&name, &[]) {
            return Some(decl_id);
        }

        let text = String::from_utf8_lossy(&name);
        let mut parts = text.split_whitespace();
        let first = engine_state.find_decl(parts.next()?.as_bytes(), &[])?;
        // A shadowing alias can keep adding words, e.g. `alias str = str trim`.
        // Track the declaration, since the expanded name may never repeat.
        if !visited.insert(first) {
            return None;
        }

        let alias = engine_state.get_decl(first).as_alias()?;
        let nu_protocol::ast::Expr::Call(call) = &alias.wrapped_call.expr else {
            return None;
        };
        let remaining = parts.collect::<Vec<_>>();
        if remaining.is_empty() {
            return Some(call.decl_id);
        }
        let target = engine_state.get_decl(call.decl_id).name();
        name = std::borrow::Cow::Owned(format!("{target} {}", remaining.join(" ")).into_bytes());
    }
}

fn build_help_commands(engine_state: &EngineState, span: Span) -> PipelineData {
    let commands = engine_state.get_decls_sorted(false);
    let mut found_cmds_vec = Vec::new();

    for (decl_name_bytes, decl_id) in commands {
        let decl = engine_state.get_decl(decl_id);
        let sig = decl.signature().update_from_command(decl);

        // Use the overlay-visible name (decl_name_bytes) as the help `name` so module-qualified
        // names (e.g. "clip prefix") are shown instead of the bare signature name.
        let key = String::from_utf8_lossy(&decl_name_bytes).to_string();
        let description = sig.description;
        let search_terms = sig.search_terms;

        let command_type = decl.command_type().to_string();

        // Build table of parameters
        let param_table = {
            let mut vals = vec![];

            for required_param in &sig.required_positional {
                vals.push(Value::record(
                    record! {
                        "name" => Value::string(&required_param.name, span),
                        "type" => Value::string(required_param.shape.to_string(), span),
                        "required" => Value::bool(true, span),
                        "description" => Value::string(&required_param.desc, span),
                    },
                    span,
                ));
            }

            for optional_param in &sig.optional_positional {
                vals.push(Value::record(
                    record! {
                        "name" => Value::string(&optional_param.name, span),
                        "type" => Value::string(optional_param.shape.to_string(), span),
                        "required" => Value::bool(false, span),
                        "description" => Value::string(&optional_param.desc, span),
                    },
                    span,
                ));
            }

            if let Some(rest_positional) = &sig.rest_positional {
                vals.push(Value::record(
                    record! {
                        "name" => Value::string(format!("...{}", rest_positional.name), span),
                        "type" => Value::string(rest_positional.shape.to_string(), span),
                        "required" => Value::bool(false, span),
                        "description" => Value::string(&rest_positional.desc, span),
                    },
                    span,
                ));
            }

            for named_param in &sig.named {
                let name = match (named_param.long_name(), named_param.short) {
                    (Some(long), Some(short)) => format!("--{long}(-{short})"),
                    (Some(long), None) => format!("--{long}"),
                    (None, Some(short)) => format!("-{short}"),
                    (None, None) => format!("--{}", named_param.long),
                };

                let typ = if let Some(arg) = &named_param.arg {
                    arg.to_string()
                } else {
                    "switch".to_string()
                };

                vals.push(Value::record(
                    record! {
                        "name" => Value::string(name, span),
                        "type" => Value::string(typ, span),
                        "required" => Value::bool(named_param.required, span),
                        "description" => Value::string(&named_param.desc, span),
                    },
                    span,
                ));
            }

            Value::list(vals, span)
        };

        // Build the signature input/output table
        let input_output_table = {
            let mut vals = vec![];

            for (input_type, output_type) in sig.input_output_types {
                vals.push(Value::record(
                    record! {
                        "input" => Value::string(input_type.to_string(), span),
                        "output" => Value::string(output_type.to_string(), span),
                    },
                    span,
                ));
            }

            Value::list(vals, span)
        };

        let record = record! {
            "name" => Value::string(key, span),
            "category" => Value::string(sig.category.to_string(), span),
            "command_type" => Value::string(command_type, span),
            "description" => Value::string(description, span),
            "params" => param_table,
            "input_output" => input_output_table,
            "search_terms" => Value::string(search_terms.join(", "), span),
            "is_const" => Value::bool(decl.is_const(), span),
        };

        found_cmds_vec.push(Value::record(record, span));
    }

    Value::list(found_cmds_vec, span).into_pipeline_data()
}

#[cfg(test)]
mod test {
    #[test]
    fn test_examples() -> nu_test_support::Result {
        use super::HelpCommands;
        nu_test_support::test().examples(HelpCommands)
    }
}
